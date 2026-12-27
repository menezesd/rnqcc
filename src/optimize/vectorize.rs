//! Vectorize the prefix of canonical, unit-stride array loops. The original
//! loop remains the scalar path, including the final value of its induction
//! variable. The target tests for forward memory dependences at run time.
use super::instr_utils::for_each_instr_source_var;
use crate::backend::{common::AliasedVars, simd};
use crate::types::{
    Arch, CType, TackyAsmOperand, TackyAsmOperandKind, TackyBinaryOp as B, TackyInlineAsm,
    TackyInstr as I, TackyProgram, TackyTopLevel, TackyVal as V,
};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

pub(crate) fn run(program: &mut TackyProgram, arch: Arch, volatile: Option<&HashSet<String>>) {
    if !matches!(arch, Arch::AArch64 | Arch::X86_64) {
        return;
    }
    for item in &mut program.top_level {
        let TackyTopLevel::Function(f) = item else {
            continue;
        };
        // A cast can specify volatile on a single dereference without a
        // volatile declaration. Keep the source-level exclusion as well.
        if volatile.is_some_and(|names| names.contains(&f.name)) {
            continue;
        }
        if !f.body.iter().any(|i| {
            matches!(
                i,
                I::Store {
                    volatile: false,
                    ..
                }
            )
        }) {
            continue;
        }
        let aliases = AliasedVars::new(&f.body, &program.global_vars);
        let prefixes: Vec<_> = f
            .body
            .iter()
            .enumerate()
            .filter_map(|(pos, i)| {
                if !matches!(i, I::Label(_)) {
                    return None;
                }
                let (init, prefix) =
                    recognize(&f.body, pos, &program.symbol_types, &aliases, arch)?;
                Some((pos, init, prefix))
            })
            .collect();
        for (pos, init, prefix) in prefixes.into_iter().rev() {
            // Move any hoisted bound constants ahead of the vector prefix.
            // The prefix initializes the index on every path.
            f.body[init..pos].rotate_left(1);
            f.body[pos - 1] = prefix;
        }
    }
}

fn var(v: &V) -> Option<&str> {
    if let V::Var(name) = v {
        Some(name)
    } else {
        None
    }
}

fn recognize(
    body: &[I],
    pos: usize,
    types: &IndexMap<String, CType>,
    aliases: &AliasedVars<'_>,
    arch: Arch,
) -> Option<(usize, I)> {
    let [I::Label(header), I::Binary {
        op: B::LessThan,
        left: index,
        right: bound,
        dst: cond,
    }, I::JumpIfZero(check, exit), rest @ ..] = &body[pos..]
    else {
        return None;
    };
    let iv = var(index)?;
    let index_type = *types.get(iv)?;
    if cond != check
        || aliases.contains(iv)
        || !matches!(
            index_type,
            CType::Int | CType::UInt | CType::Long | CType::ULong
        )
    {
        return None;
    }
    match bound {
        V::Var(name)
            if name != iv && !aliases.contains(name) && types.get(name) == Some(&index_type) => {}
        V::Constant(n) if (2..=i64::from(i32::MAX)).contains(n) => (),
        _ => return None,
    }

    // Skip hoisted constants, never a branch, side effect or implicit entry.
    let init = body[..pos]
        .iter()
        .rposition(|i| !matches!(i, I::Copy { src: V::Constant(_), dst } if dst != index))?;
    if !matches!(&body[init], I::Copy {src: V::Constant(0), dst} if dst == index) {
        return None;
    }
    let split = rest
        .iter()
        .take(12)
        .position(|i| matches!(i, I::Binary { .. }))?;
    let [I::Binary {
        op,
        left,
        right,
        dst: result,
    }, I::Store {
        volatile: false,
        src,
        dst_ptr,
    }, I::Binary {
        op: B::Add,
        left: i,
        right: V::Constant(1),
        dst: next,
    }, I::Copy {
        src: inc,
        dst: updated,
    }, I::Jump(back), I::Label(done), ..] = &rest[split..]
    else {
        return None;
    };
    if result != src
        || i != index
        || next != inc
        || updated != index
        || back != header
        || exit != done
    {
        return None;
    }
    let elem = *types.get(var(result)?)?;
    if !matches!(
        elem,
        CType::Int | CType::UInt | CType::Long | CType::ULong | CType::Float | CType::Double
    ) || types.get(var(left)?) != Some(&elem)
        || types.get(var(right)?) != Some(&elem)
    {
        return None;
    }
    let mut indices = HashSet::from([iv]);
    let mut addresses = HashMap::new();
    let mut loads = HashMap::new();
    let mut defined = HashSet::new();
    for insn in &rest[..split] {
        let temp = match insn {
            I::Copy { src, dst } | I::ZeroExtend { src, dst } | I::SignExtend { src, dst }
                if src == index && types.get(var(dst)?)?.size() == 8 =>
            {
                indices.insert(var(dst)?);
                var(dst)?
            }
            I::AddPtr {
                ptr,
                index: subscript,
                scale,
                dst,
            } if indices.contains(var(subscript)?)
                && *scale == i64::from(elem.size())
                && types.get(var(ptr)?) == Some(&CType::Pointer) =>
            {
                addresses.insert(var(dst)?, ptr);
                var(dst)?
            }
            I::Load {
                volatile: false,
                src_ptr,
                dst,
            } => {
                loads.insert(var(dst)?, *addresses.get(var(src_ptr)?)?);
                var(dst)?
            }
            _ => return None,
        };
        if !defined.insert(temp) {
            return None;
        }
    }
    let dest = *addresses.get(var(dst_ptr)?)?;
    let a = *loads.get(var(left)?)?;
    let b = *loads.get(var(right)?)?;
    if loads.len() != 2
        || !defined.insert(var(result)?)
        || !defined.insert(var(next)?)
        || !defined.insert(var(cond)?)
    {
        return None;
    }
    // No observable scalar assignments may be skipped. No definitions in
    // the loop may feed the addresses, bound, or code outside the loop.
    if defined
        .iter()
        .any(|name| !name.starts_with("__rnqcc_tmp.") || aliases.contains(name))
        || [dest, a, b, bound, index]
            .iter()
            .filter_map(|v| var(v))
            .any(|v| aliases.contains(v) || defined.contains(v))
    {
        return None;
    }
    for insn in body[..pos].iter().chain(&rest[split + 5..]) {
        let mut escapes = false;
        for_each_instr_source_var(insn, |name| escapes |= defined.contains(name));
        if escapes {
            return None;
        }
    }
    let (template, clobbers) = simd::loop_prefix(arch, op, elem, index_type)?;
    // Align the three pointers and count with incoming ABI registers.
    let registers = match arch {
        Arch::AArch64 => ['4', '0', '1', '2', '3'],
        Arch::X86_64 => ['a', 'D', 'S', 'd', 'c'],
        _ => return None,
    };
    let operands = [index, dest, a, b, bound]
        .into_iter()
        .enumerate()
        .map(|(k, value)| TackyAsmOperand {
            name: None,
            kind: TackyAsmOperandKind::Reg {
                specific: Some(registers[k]),
            },
            val: value.clone(),
            tied_to: None,
            early_clobber: k == 0,
        })
        .collect();
    Some((
        init,
        I::InlineAsm(Box::new(TackyInlineAsm {
            precise_clobbers: true,
            template,
            operands,
            num_outputs: 1,
            clobbers,
            basic: false,
        })),
    ))
}
