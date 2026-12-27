use crate::types::*;
use std::collections::{HashMap, HashSet};

use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};

#[derive(Debug, Clone)]
struct InlineCandidate {
    params: Vec<String>,
    body: Vec<TackyInstr>,
    return_value: Option<TackyVal>,
}

#[derive(Debug, Clone)]
struct InlineMetadataCopy {
    original: String,
    renamed: String,
}

struct InlineExpansion<'a> {
    call_id: usize,
    renames: HashMap<String, String>,
    static_vars: &'a HashSet<String>,
    symbols: &'a indexmap::IndexMap<String, CType>,
    metadata: Vec<InlineMetadataCopy>,
}

pub(super) fn inline_functions(program: &mut TackyProgram, static_vars: &HashSet<String>) {
    let mut next_call_id = 0;
    // Follow small private call chains from leaves back to callers. A new
    // candidate must still fit the size budget after expanding its children.
    // Recursive groups never become leaves.
    for round in 0..4 {
        if !inline_round(program, static_vars, &mut next_call_id, round > 0) {
            break;
        }
    }
}

fn inline_round(
    program: &mut TackyProgram,
    static_vars: &HashSet<String>,
    next_call_id: &mut usize,
    followup: bool,
) -> bool {
    let mut candidates =
        collect_inline_candidates(&program.top_level, &program.symbol_types, static_vars);
    if followup {
        // Avoid multiplying code size in shared wrappers. Relocatable
        // asm-goto needs a separate patch site for each inlined call.
        let mut calls = HashMap::<&str, usize>::new();
        for item in &program.top_level {
            if let TackyTopLevel::Function(f) = item {
                for ins in &f.body {
                    if let TackyInstr::FunCall {
                        name,
                        indirect: false,
                        ..
                    } = ins
                    {
                        *calls.entry(name).or_default() += 1;
                    }
                }
            }
        }
        candidates.retain(|name, c| {
            calls.get(name.as_str()).is_some_and(|&count| {
                count == 1 || c.body.len() <= 6 || c.body.iter().any(is_relocatable_asm)
            })
        });
    }
    if candidates.is_empty() {
        return false;
    }

    let symbols = &program.symbol_types;
    let alignments = &program.symbol_alignments;
    let array_sizes = &program.array_sizes;
    let var_struct_tags = &program.var_struct_tags;
    let mut metadata = Vec::with_capacity(program.top_level.len());
    let mut expanded_wrapper = false;

    for top in &mut program.top_level {
        let TackyTopLevel::Function(func) = top else {
            continue;
        };
        let original_body = std::mem::take(&mut func.body);
        let mut rewritten = Vec::with_capacity(original_body.len());
        for instr in original_body {
            if let Some(expansion) = inline_call_instr(
                &instr,
                &func.name,
                &candidates,
                static_vars,
                symbols,
                &mut metadata,
                next_call_id,
            ) {
                expanded_wrapper |= !func.global;
                rewritten.extend(expansion);
            } else {
                rewritten.push(instr);
            }
        }
        func.body = rewritten;
    }

    let mut metadata_updates = Vec::with_capacity(metadata.len());
    for copy in metadata {
        metadata_updates.push((
            copy.renamed,
            symbols.get(&copy.original).copied(),
            alignments.get(&copy.original).copied(),
            array_sizes.get(&copy.original).copied(),
            program.short_vectors.get(&copy.original).copied(),
            var_struct_tags.get(&copy.original).cloned(),
        ));
    }

    for (renamed, ty, alignment, size, vector, tag) in metadata_updates {
        if let Some(ty) = ty {
            program.symbol_types.insert(renamed.clone(), ty);
        }
        if let Some(alignment) = alignment {
            program.symbol_alignments.insert(renamed.clone(), alignment);
        }
        if let Some(size) = size {
            program.array_sizes.insert(renamed.clone(), size);
        }
        if let Some(size) = vector {
            program.short_vectors.insert(renamed.clone(), size);
        }
        if let Some(tag) = tag {
            program.var_struct_tags.insert(renamed, tag);
        }
    }
    expanded_wrapper
}

fn is_relocatable_asm(i: &TackyInstr) -> bool {
    matches!(i, TackyInstr::InlineAsm(asm)
        if !asm.basic && asm.template.contains("%=")
            && asm.operands.iter().any(|op| matches!(op.kind, TackyAsmOperandKind::Symbol(_))))
}

fn collect_inline_candidates(
    top_level: &[TackyTopLevel],
    symbols: &indexmap::IndexMap<String, CType>,
    static_vars: &HashSet<String>,
) -> HashMap<String, InlineCandidate> {
    let private: HashSet<_> = top_level
        .iter()
        .filter_map(|item| match item {
            TackyTopLevel::Function(f) if !f.global => Some(f.name.as_str()),
            _ => None,
        })
        .collect();
    // Section placement can encode lifetime boundaries. Inlining an explicit
    // section wrapper would move its references into the caller's section.
    let placed: HashSet<_> = top_level
        .iter()
        .filter_map(|item| {
            let TackyTopLevel::StaticVar(v) = item else {
                return None;
            };
            let (SymbolAttribute::Section(_) | SymbolAttribute::NoInline, name) =
                SymbolAttribute::from_marker(&v.name)?
            else {
                return None;
            };
            Some(name)
        })
        .collect();
    let mut candidates = HashMap::with_capacity(top_level.len());
    for top in top_level {
        let TackyTopLevel::Function(func) = top else {
            continue;
        };
        if placed.contains(func.name.as_str()) {
            continue;
        }
        if let Some(candidate) = inline_candidate(func, symbols, static_vars, &private) {
            candidates.insert(func.name.clone(), candidate);
        }
    }
    candidates
}

fn inline_candidate(
    func: &TackyFunction,
    symbols: &indexmap::IndexMap<String, CType>,
    static_vars: &HashSet<String>,
    private: &HashSet<&str>,
) -> Option<InlineCandidate> {
    if func.global
        || matches!(func.return_type, CType::Struct | CType::LongDouble)
        || !func.stack_params.is_empty()
        || !func.memory_param_blocks.is_empty()
        || !func.struct_param_groups.is_empty()
    {
        return None;
    }

    // Inline simple wrappers of public routines. Keep calls to private
    // helpers intact for interprocedural argument and bounds propagation.
    // Lowering may append an unreachable return after the source return.
    let tail = match func.body.as_slice() {
        [prefix @ .., TackyInstr::Return(_)]
            if matches!(prefix.last(), Some(TackyInstr::Return(_))) =>
        {
            prefix
        }
        body => body,
    };
    // Source locations have no execution cost. Preserve them on the
    // expanded instructions, but ignore them when recognizing wrappers.
    let forwards = match tail {
        [prefix @ .., TackyInstr::FunCall {
            name,
            dst,
            indirect: false,
            variadic: false,
            hidden_return: false,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups,
            ..
        }, TackyInstr::Return(v)] => {
            !private.contains(name.as_str())
                && dst == v
                && memory_arg_blocks.is_empty()
                && struct_arg_groups.is_empty()
                && hfa_arg_groups.is_empty()
                && prefix.iter().all(|i| {
                    matches!(
                        i,
                        TackyInstr::Copy { .. }
                            | TackyInstr::SourceLine(_)
                            | TackyInstr::SignExtend { .. }
                            | TackyInstr::ZeroExtend { .. }
                            | TackyInstr::Truncate { .. }
                    )
                })
        }
        _ => false,
    };
    // A one-instruction memory wrapper has no outputs or labels to remap.
    let mut ops = tail
        .iter()
        .filter(|i| !matches!(i, TackyInstr::SourceLine(_)));
    let memory_wrapper = match (ops.next(), ops.next(), ops.next()) {
        (Some(TackyInstr::InlineAsm(asm)), Some(TackyInstr::Return(_)), None) => {
            func.return_type == CType::Void
                && !asm.basic
                && asm.num_outputs == 0
                && matches!(asm.operands.as_slice(), [op] if op.kind == TackyAsmOperandKind::Mem)
                && !asm.template.contains(':')
        }
        _ => false,
    };
    let mut body = Vec::with_capacity(func.body.len());
    let mut return_value = None;
    let branching = func.body.iter().any(is_relocatable_asm);
    // A synthetic return immediately after an unconditional return is dead
    // for every candidate (including a pure integer or bit-count helper).
    let instructions = tail;
    for (index, instr) in instructions.iter().enumerate() {
        match instr {
            TackyInstr::Nop => {}
            TackyInstr::Return(_) if branching && index + 1 != instructions.len() => {
                body.push(instr.clone());
            }
            TackyInstr::SourceLine(_) => body.push(instr.clone()),
            TackyInstr::Return(value) if return_value.is_none() => {
                return_value = Some(value.clone());
            }
            TackyInstr::Return(_) => return None,
            _ if return_value.is_some() => return None,
            TackyInstr::InlineAsm(_) if memory_wrapper || is_relocatable_asm(instr) => {
                body.push(instr.clone())
            }
            TackyInstr::FunCall { .. } if forwards => body.push(instr.clone()),
            _ if is_inline_safe_instr(instr) => body.push(instr.clone()),
            _ => return None,
        }
    }
    if body
        .iter()
        .filter(|i| !matches!(i, TackyInstr::SourceLine(_)))
        .count()
        > if branching { 32 } else { 16 }
    {
        return None;
    }
    let return_value = return_value?;
    if func
        .params
        .iter()
        .any(|name| !static_vars.contains(name) && !symbols.contains_key(name))
    {
        return None;
    }
    for instr in &body {
        let mut rejected = false;
        for_each_instr_defined_var(instr, |name| {
            if static_vars.contains(name) || !symbols.contains_key(name) {
                rejected = true;
            }
        });
        if rejected {
            return None;
        }
        for_each_instr_source_var(instr, |name| {
            if !static_vars.contains(name) && !symbols.contains_key(name) {
                rejected = true;
            }
        });
        if rejected {
            return None;
        }
    }
    // Label addresses must refer to a label in this expansion. In
    // particular, don't clone a reference to another function's label.
    for instr in &body {
        if let TackyInstr::LoadLabelAddress(label, _) = instr {
            if !body
                .iter()
                .any(|i| matches!(i, TackyInstr::Label(l) if l == label))
            {
                return None;
            }
        }
    }
    if let TackyVal::Var(name) = &return_value {
        if !static_vars.contains(name) && !symbols.contains_key(name) {
            return None;
        }
    }

    Some(InlineCandidate {
        params: func.params.clone(),
        body,
        return_value: (func.return_type != CType::Void).then_some(return_value),
    })
}

fn is_inline_safe_instr(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::Copy { .. }
            | TackyInstr::Unary { .. }
            | TackyInstr::Truncate { .. }
            | TackyInstr::SignExtend { .. }
            | TackyInstr::ZeroExtend { .. }
            | TackyInstr::DoubleToInt { .. }
            | TackyInstr::FloatToInt { .. }
            | TackyInstr::DoubleToUInt { .. }
            | TackyInstr::FloatToUInt { .. }
            | TackyInstr::IntToDouble { .. }
            | TackyInstr::IntToFloat { .. }
            | TackyInstr::UIntToDouble { .. }
            | TackyInstr::UIntToFloat { .. }
            | TackyInstr::FloatToDouble { .. }
            | TackyInstr::DoubleToFloat { .. }
            | TackyInstr::Store { .. }
            | TackyInstr::Label(_)
            | TackyInstr::LoadLabelAddress(_, _)
            | TackyInstr::Jump(_)
            | TackyInstr::JumpIfZero(_, _)
            | TackyInstr::JumpIfNotZero(_, _)
            | TackyInstr::AddPtr { .. }
            | TackyInstr::Binary { .. }
    )
}

fn inline_call_instr(
    instr: &TackyInstr,
    caller_name: &str,
    candidates: &HashMap<String, InlineCandidate>,
    static_vars: &HashSet<String>,
    symbols: &indexmap::IndexMap<String, CType>,
    metadata: &mut Vec<InlineMetadataCopy>,
    next_call_id: &mut usize,
) -> Option<Vec<TackyInstr>> {
    let TackyInstr::FunCall {
        name,
        args,
        dst,
        stack_arg_indices,
        memory_arg_blocks,
        struct_arg_groups,
        variadic,
        hidden_return,
        indirect,
        ..
    } = instr
    else {
        return None;
    };
    if name == caller_name
        || *variadic
        || *hidden_return
        || *indirect
        || !stack_arg_indices.is_empty()
        || !memory_arg_blocks.is_empty()
        || !struct_arg_groups.is_empty()
    {
        return None;
    }
    let candidate = candidates.get(name)?;
    if candidate.params.len() != args.len() {
        return None;
    }
    let TackyVal::Var(dst_name) = dst else {
        return None;
    };
    if candidate.return_value.is_some()
        && matches!(
            symbols.get(dst_name),
            Some(CType::Void | CType::Struct | CType::LongDouble)
        )
    {
        return None;
    }

    let mut expansion = InlineExpansion {
        call_id: *next_call_id,
        renames: HashMap::new(),
        static_vars,
        symbols,
        metadata: Vec::with_capacity(candidate.params.len() + candidate.body.len()),
    };
    *next_call_id += 1;

    let mut rewritten = Vec::with_capacity(candidate.params.len() + candidate.body.len() + 1);
    for (param, arg) in candidate.params.iter().zip(args) {
        let renamed_param = expansion.rename_var(param);
        rewritten.push(TackyInstr::Copy {
            src: arg.clone(),
            dst: TackyVal::Var(renamed_param),
        });
    }
    let mut join = None;
    for instr in &candidate.body {
        if let TackyInstr::Return(value) = instr {
            if candidate.return_value.is_some() {
                rewritten.push(TackyInstr::Copy {
                    src: rename_inline_val(value, &mut expansion),
                    dst: dst.clone(),
                });
            }
            let label = join.get_or_insert_with(|| expansion.label("return"));
            rewritten.push(TackyInstr::Jump(label.clone()));
        } else {
            rewritten.push(rename_inline_instr(instr, &mut expansion));
        }
    }
    if let Some(value) = &candidate.return_value {
        rewritten.push(TackyInstr::Copy {
            src: rename_inline_val(value, &mut expansion),
            dst: dst.clone(),
        });
    }
    if let Some(label) = join {
        rewritten.push(TackyInstr::Label(label));
    }
    metadata.extend(expansion.metadata);
    Some(rewritten)
}

impl InlineExpansion<'_> {
    fn label(&self, original: &str) -> String {
        format!("inline.{}.{}", self.call_id, original)
    }

    fn rename_var(&mut self, name: &str) -> String {
        if self.static_vars.contains(name) {
            return name.to_string();
        }
        if let Some(renamed) = self.renames.get(name) {
            return renamed.clone();
        }
        let renamed = format!("__rnqcc_inline.{}.{}", self.call_id, name);
        if self.symbols.contains_key(name) {
            self.metadata.push(InlineMetadataCopy {
                original: name.to_string(),
                renamed: renamed.clone(),
            });
        }
        self.renames.insert(name.to_string(), renamed.clone());
        renamed
    }
}

fn rename_inline_val(val: &TackyVal, expansion: &mut InlineExpansion<'_>) -> TackyVal {
    match val {
        TackyVal::Var(name) => TackyVal::Var(expansion.rename_var(name)),
        _ => val.clone(),
    }
}

fn rename_inline_instr(instr: &TackyInstr, expansion: &mut InlineExpansion<'_>) -> TackyInstr {
    match instr {
        TackyInstr::FunCall { .. } => {
            let mut call = instr.clone();
            if let TackyInstr::FunCall { args, dst, .. } = &mut call {
                for arg in args {
                    *arg = rename_inline_val(arg, expansion);
                }
                *dst = rename_inline_val(dst, expansion);
            }
            call
        }
        TackyInstr::InlineAsm(asm) => {
            let mut asm = asm.clone();
            for op in &mut asm.operands {
                if !matches!(op.kind, TackyAsmOperandKind::Symbol(_)) {
                    op.val = rename_inline_val(&op.val, expansion);
                }
            }
            TackyInstr::InlineAsm(asm)
        }
        TackyInstr::Label(label) => TackyInstr::Label(expansion.label(label)),
        TackyInstr::Jump(label) => TackyInstr::Jump(expansion.label(label)),
        TackyInstr::JumpIfZero(v, label) => {
            TackyInstr::JumpIfZero(rename_inline_val(v, expansion), expansion.label(label))
        }
        TackyInstr::JumpIfNotZero(v, label) => {
            TackyInstr::JumpIfNotZero(rename_inline_val(v, expansion), expansion.label(label))
        }
        TackyInstr::LoadLabelAddress(label, dst) => {
            TackyInstr::LoadLabelAddress(expansion.label(label), rename_inline_val(dst, expansion))
        }
        TackyInstr::Store {
            volatile,
            src,
            dst_ptr,
        } => TackyInstr::Store {
            volatile: *volatile,
            src: rename_inline_val(src, expansion),
            dst_ptr: rename_inline_val(dst_ptr, expansion),
        },
        TackyInstr::Copy { src, dst } => TackyInstr::Copy {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::Unary { op, src, dst } => TackyInstr::Unary {
            op: op.clone(),
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::Binary {
            op,
            left,
            right,
            dst,
        } => TackyInstr::Binary {
            op: op.clone(),
            left: rename_inline_val(left, expansion),
            right: rename_inline_val(right, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::Truncate { src, dst } => TackyInstr::Truncate {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::SignExtend { src, dst } => TackyInstr::SignExtend {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::ZeroExtend { src, dst } => TackyInstr::ZeroExtend {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::DoubleToInt { src, dst } => TackyInstr::DoubleToInt {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::FloatToInt { src, dst } => TackyInstr::FloatToInt {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::DoubleToUInt { src, dst } => TackyInstr::DoubleToUInt {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::FloatToUInt { src, dst } => TackyInstr::FloatToUInt {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::IntToDouble { src, dst } => TackyInstr::IntToDouble {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::IntToFloat { src, dst } => TackyInstr::IntToFloat {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::UIntToDouble { src, dst } => TackyInstr::UIntToDouble {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::UIntToFloat { src, dst } => TackyInstr::UIntToFloat {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::FloatToDouble { src, dst } => TackyInstr::FloatToDouble {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::DoubleToFloat { src, dst } => TackyInstr::DoubleToFloat {
            src: rename_inline_val(src, expansion),
            dst: rename_inline_val(dst, expansion),
        },
        TackyInstr::AddPtr {
            ptr,
            index,
            scale,
            dst,
        } => TackyInstr::AddPtr {
            ptr: rename_inline_val(ptr, expansion),
            index: rename_inline_val(index, expansion),
            scale: *scale,
            dst: rename_inline_val(dst, expansion),
        },
        _ => instr.clone(),
    }
}
