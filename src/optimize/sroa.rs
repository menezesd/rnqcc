//! Scalar replacement of aggregates: keep the members of a local structure in
//! variables of their own when its address is never needed.
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::types::*;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Splitting larger objects mostly trades memory operands for spills.
const MAX_MEMBERS: usize = 16;

/// Byte size of a scalar that can stand for part of an aggregate.
fn scalar_size(ty: CType) -> Option<i64> {
    Some(match ty {
        CType::Char | CType::SChar | CType::UnsignedPlainChar | CType::UChar | CType::Bool => 1,
        CType::Short | CType::UShort => 2,
        CType::Int | CType::UInt | CType::Float => 4,
        CType::Long | CType::ULong | CType::Pointer | CType::Double => 8,
        CType::Vector128 => 16,
        CType::Vector256 => 32,
        _ => return None,
    })
}

fn value_type(value: &TackyVal, program: &TackyProgram) -> Option<CType> {
    match value {
        TackyVal::Constant(c) if i32::try_from(*c).is_ok() => Some(CType::Int),
        TackyVal::Constant(_) => Some(CType::Long),
        TackyVal::DoubleConstant(_) => Some(CType::Double),
        // A vector that is still an object has no register to copy to.
        TackyVal::Var(name)
            if !program.short_vectors.contains_key(name)
                || !program.array_sizes.contains_key(name) =>
        {
            program.symbol_types.get(name).copied()
        }
        _ => None,
    }
}

#[derive(Default)]
struct Aggregates {
    /// Objects joined by a whole-structure copy have to be split alike.
    parent: HashMap<String, String>,
    rejected: HashSet<String>,
    /// Members by offset, for the representative of each group.
    members: HashMap<String, BTreeMap<i64, CType>>,
}

impl Aggregates {
    fn root(&self, name: &str) -> Option<String> {
        let mut name = self.parent.get_key_value(name)?.0;
        while let Some(parent) = self.parent.get(name).filter(|parent| *parent != name) {
            name = parent;
        }
        Some(name.clone())
    }

    fn accept(&self, name: &str) -> Option<&BTreeMap<i64, CType>> {
        let root = self.root(name)?;
        (!self.rejected.contains(&root))
            .then(|| self.members.get(&root))
            .flatten()
    }
}

fn member_name(aggregate: &str, offset: i64) -> String {
    format!("{aggregate}.member{offset}")
}

/// Returns the names of the functions that changed.
pub(super) fn replace_aggregates(
    program: &mut TackyProgram,
    static_vars: &HashSet<String>,
) -> HashSet<String> {
    let mut changed = HashSet::new();
    let mut functions = std::mem::take(&mut program.top_level);
    for item in &mut functions {
        if let TackyTopLevel::Function(func) = item {
            if replace_in_function(func, program, static_vars) {
                changed.insert(func.name.clone());
            }
        }
    }
    program.top_level = functions;
    changed
}

fn replace_in_function(
    func: &mut TackyFunction,
    program: &mut TackyProgram,
    static_vars: &HashSet<String>,
) -> bool {
    // A second return from setjmp has to find memory, not old registers.
    if func.body.iter().any(|instr| {
        matches!(
            instr,
            TackyInstr::BuiltinSetjmp { .. } | TackyInstr::BuiltinLongjmp { .. }
        ) || matches!(instr, TackyInstr::FunCall { name, .. } if name.contains("setjmp"))
    }) {
        return false;
    }
    let size_of = |name: &str| {
        program.array_sizes.get(name).copied().or_else(|| {
            let tag = program.var_struct_tags.get(name)?;
            Some(program.struct_defs.get(tag)?.size)
        })
    };
    let mut found = Aggregates::default();
    for instr in &func.body {
        let names: [Option<&String>; 2] = match instr {
            TackyInstr::CopyToOffset { dst_name: name, .. }
            | TackyInstr::CopyFromOffset { src_name: name, .. } => [Some(name), None],
            TackyInstr::CopyStruct { src_name, dst_name } => [Some(src_name), Some(dst_name)],
            _ => continue,
        };
        for name in names.into_iter().flatten() {
            if !static_vars.contains(name)
                && !program.short_vectors.contains_key(name)
                && !func.params.contains(name)
                && !func.memory_param_blocks.iter().any(|(_, n, _)| n == name)
                && size_of(name).is_some()
            {
                found
                    .parent
                    .entry(name.clone())
                    .or_insert_with(|| name.clone());
            }
        }
    }
    if found.parent.is_empty() {
        return false;
    }

    // A temporary with one definition, a constant, stands for that constant.
    let mut definitions: HashMap<&str, usize> = HashMap::new();
    let mut constants: HashMap<&str, i64> = HashMap::new();
    for instr in &func.body {
        for_each_instr_defined_var(instr, |name| {
            if let Some((name, _)) = program.symbol_types.get_key_value(name) {
                *definitions.entry(name).or_default() += 1;
            }
        });
        if let TackyInstr::Copy {
            src: TackyVal::Constant(value),
            dst: TackyVal::Var(name),
        } = instr
        {
            constants.insert(name, *value);
        }
    }
    constants.retain(|name, _| {
        name.contains("__rnqcc_tmp.")
            && definitions.get(name) == Some(&1)
            && program
                .symbol_types
                .get(*name)
                .is_some_and(|ty| !ty.is_floating())
    });
    let constant = |value: &TackyVal| match value {
        TackyVal::Constant(value) => Some(*value),
        TackyVal::Var(name) => constants.get(name.as_str()).copied(),
        _ => None,
    };

    let mut rejected: Vec<String> = Vec::new();
    for instr in &func.body {
        match instr {
            TackyInstr::CopyStruct { src_name, dst_name } => {
                match (found.root(src_name), found.root(dst_name)) {
                    (Some(src), Some(dst)) if size_of(src_name) == size_of(dst_name) => {
                        found.parent.insert(src, dst);
                    }
                    _ => rejected.extend([src_name.clone(), dst_name.clone()]),
                }
            }
            TackyInstr::CopyToOffset { src: value, .. }
            | TackyInstr::CopyFromOffset { dst: value, .. } => {
                if let TackyVal::Var(name) = value {
                    rejected.push(name.clone());
                }
            }
            _ => {
                for_each_instr_source_var(instr, |name| rejected.push(name.to_string()));
                for_each_instr_defined_var(instr, |name| rejected.push(name.to_string()));
            }
        }
    }
    // Only writes of constants may cover several members at once, as the
    // clearing of a structure before its initializer does.
    for instr in &func.body {
        let (name, offset, value) = match instr {
            TackyInstr::CopyToOffset {
                src,
                dst_name,
                offset,
            } if constant(src).is_none() => (dst_name, *offset, src),
            TackyInstr::CopyFromOffset {
                src_name,
                offset,
                dst,
            } => (src_name, *offset, dst),
            _ => continue,
        };
        let Some(root) = found.root(name) else {
            continue;
        };
        let Some(ty) = value_type(value, program).filter(|&ty| scalar_size(ty).is_some()) else {
            rejected.push(root);
            continue;
        };
        let same_storage = |known: CType| {
            scalar_size(known) == scalar_size(ty)
                && known.is_floating() == ty.is_floating()
                && (known == CType::Bool) == (ty == CType::Bool)
        };
        let known = *found
            .members
            .entry(root.clone())
            .or_default()
            .entry(offset)
            .or_insert(ty);
        if !same_storage(known) {
            rejected.push(root);
        }
    }
    for name in rejected {
        if let Some(root) = found.root(&name) {
            found.rejected.insert(root);
        }
    }
    for (root, members) in &found.members {
        let mut end = 0;
        for (&offset, &ty) in members {
            if offset < end {
                found.rejected.insert(root.clone());
            }
            end = offset + scalar_size(ty).unwrap_or(0);
        }
        if members.len() > MAX_MEMBERS {
            found.rejected.insert(root.clone());
        }
    }
    // Every member has to be covered completely, or not at all, by a constant.
    let mut splits: HashMap<usize, Vec<(i64, TackyVal)>> = HashMap::new();
    for (index, instr) in func.body.iter().enumerate() {
        let TackyInstr::CopyToOffset {
            src,
            dst_name,
            offset,
        } = instr
        else {
            continue;
        };
        let (Some(bits), Some(root)) = (constant(src), found.root(dst_name)) else {
            continue;
        };
        let size = value_type(src, program).and_then(scalar_size);
        let Some(members) = found.members.get(&root) else {
            continue;
        };
        let Some(size) = size else {
            found.rejected.insert(root);
            continue;
        };
        let mut parts = Vec::new();
        for (&at, &ty) in members {
            let width = scalar_size(ty).unwrap_or(0);
            if at + width <= *offset || at >= offset + size {
                continue;
            }
            let shifted = bits >> ((at - offset).clamp(0, 7) * 8);
            let value = match (width, ty) {
                _ if at < *offset || at + width > offset + size => None,
                _ if ty.is_floating() => (bits == 0).then_some(TackyVal::DoubleConstant(0.0)),
                (8, _) => Some(TackyVal::Constant(shifted)),
                (4, CType::UInt) => Some(TackyVal::Constant(i64::from(shifted as u32))),
                (4, _) => Some(TackyVal::Constant(i64::from(shifted as i32))),
                (2, CType::UShort) => Some(TackyVal::Constant(i64::from(shifted as u16))),
                (2, _) => Some(TackyVal::Constant(i64::from(shifted as i16))),
                (1, CType::Char | CType::SChar) => {
                    Some(TackyVal::Constant(i64::from(shifted as i8)))
                }
                (1, CType::Bool) if !(0..=1).contains(&(shifted as u8)) => None,
                _ => Some(TackyVal::Constant(i64::from(shifted as u8))),
            };
            match value {
                Some(value) => parts.push((at, value)),
                None => {
                    found.rejected.insert(root.clone());
                }
            }
        }
        splits.insert(index, parts);
    }

    let replaced: Vec<String> = found
        .parent
        .keys()
        .filter(|name| found.accept(name).is_some())
        .cloned()
        .collect();
    if replaced.is_empty() {
        return false;
    }
    let member = |name: &str, offset| TackyVal::Var(member_name(name, offset));
    let body = std::mem::take(&mut func.body);
    for (index, instr) in body.into_iter().enumerate() {
        match &instr {
            TackyInstr::CopyToOffset {
                src,
                dst_name,
                offset,
            } if found.accept(dst_name).is_some() => match splits.remove(&index) {
                Some(parts) => {
                    func.body
                        .extend(parts.into_iter().map(|(at, src)| TackyInstr::Copy {
                            src,
                            dst: member(dst_name, at),
                        }));
                }
                None => func.body.push(TackyInstr::Copy {
                    src: src.clone(),
                    dst: member(dst_name, *offset),
                }),
            },
            TackyInstr::CopyFromOffset {
                src_name,
                offset,
                dst,
            } if found.accept(src_name).is_some() => func.body.push(TackyInstr::Copy {
                src: member(src_name, *offset),
                dst: dst.clone(),
            }),
            TackyInstr::CopyStruct { src_name, dst_name } => match found.accept(src_name) {
                Some(_) if src_name == dst_name => {}
                Some(members) => {
                    for &offset in members.keys() {
                        func.body.push(TackyInstr::Copy {
                            src: member(src_name, offset),
                            dst: member(dst_name, offset),
                        });
                    }
                }
                None => func.body.push(instr),
            },
            _ => func.body.push(instr),
        }
    }
    for name in replaced {
        for (&offset, &ty) in found.accept(&name).into_iter().flatten() {
            program.symbol_types.insert(member_name(&name, offset), ty);
        }
    }
    true
}
