//! Drop internal-linkage inline functions that nothing references.
//!
//! GCC and Clang never emit an unreferenced `static inline` function. Headers
//! rely on that: their inline helpers may call functions that only some
//! programs link (CoreFoundation, a server-only object, ...). Emitting them
//! anyway turns into undefined-symbol link errors.

use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::types::*;
use std::collections::{HashMap, HashSet};

fn function_references(function: &TackyFunction, mut add: impl FnMut(&str)) {
    for instr in &function.body {
        for_each_instr_source_var(instr, &mut add);
        for_each_instr_defined_var(instr, &mut add);
        match instr {
            TackyInstr::FunCall { name, .. } => add(name),
            TackyInstr::InlineAsm(asm) => {
                for word in asm.template.split(|ch: char| {
                    !(ch.is_alphanumeric() || ch == '_' || ch == '.' || ch == '$')
                }) {
                    if !word.is_empty() {
                        add(word.trim_start_matches('_'));
                        add(word);
                    }
                }
            }
            _ => {}
        }
    }
}

fn static_init_references(init: &StaticInit, add: &mut impl FnMut(&str)) {
    match init {
        StaticInit::PointerInit(name) | StaticInit::PointerInitOffset(name, _) => add(name),
        StaticInit::LabelDiffInit(left, right, _) => {
            add(left);
            add(right);
        }
        _ => {}
    }
}

fn item_name(item: &TackyTopLevel) -> &str {
    match item {
        TackyTopLevel::Function(function) => &function.name,
        TackyTopLevel::StaticVar(var) => &var.name,
        TackyTopLevel::StaticConstant(constant) => &constant.name,
        TackyTopLevel::Alias { name, .. } => name,
    }
}

/// Remove functions in `removable` (internal-linkage inline definitions) and
/// the statics they own when no root reaches them. Everything else is a root.
pub(super) fn prune_unreferenced_inline_functions(
    top_level: &mut Vec<TackyTopLevel>,
    removable: &HashSet<String>,
    owner: &HashMap<String, String>,
) {
    if removable.is_empty() {
        return;
    }
    let used: HashSet<String> = top_level
        .iter()
        .filter_map(
            |item| match SymbolAttribute::from_marker(item_name(item))? {
                (SymbolAttribute::Used, symbol) => Some(symbol.to_string()),
                _ => None,
            },
        )
        .collect();
    let prunable = |name: &str| {
        if used.contains(name) {
            return false;
        }
        removable.contains(name) || owner.get(name).is_some_and(|f| removable.contains(f))
    };
    let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, item) in top_level.iter().enumerate() {
        index.entry(item_name(item)).or_default().push(i);
    }
    let mut reached = vec![false; top_level.len()];
    let mut work: Vec<usize> = Vec::new();
    for (i, item) in top_level.iter().enumerate() {
        if !prunable(item_name(item)) {
            reached[i] = true;
            work.push(i);
        }
    }
    // Statics owned by a function become live with it.
    let mut owned: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, function) in owner {
        owned
            .entry(function.as_str())
            .or_default()
            .push(name.as_str());
    }
    while let Some(i) = work.pop() {
        let mut names: Vec<String> = Vec::new();
        {
            let mut add = |name: &str| {
                if prunable(name) {
                    names.push(name.to_string());
                }
            };
            match &top_level[i] {
                TackyTopLevel::Function(function) => {
                    function_references(function, &mut add);
                    for name in owned.get(function.name.as_str()).into_iter().flatten() {
                        add(name);
                    }
                }
                TackyTopLevel::StaticVar(var) => {
                    for init in &var.init_values {
                        static_init_references(init, &mut add);
                        if var.name.starts_with("__rnqcc_toplevel_asm_") {
                            if let StaticInit::StringInit(text, _) = init {
                                for word in text.split(|ch: char| {
                                    !(ch.is_alphanumeric() || ch == '_' || ch == '.' || ch == '$')
                                }) {
                                    add(word);
                                    if let Some(symbol) = word.strip_prefix('_') {
                                        add(symbol);
                                    }
                                }
                            }
                        }
                    }
                }
                TackyTopLevel::StaticConstant(constant) => {
                    static_init_references(&constant.init, &mut add)
                }
                TackyTopLevel::Alias { target, .. } => add(target),
            }
        }
        for name in names {
            for &j in index.get(name.as_str()).into_iter().flatten() {
                if !reached[j] {
                    reached[j] = true;
                    work.push(j);
                }
            }
        }
    }
    let mut i = 0;
    top_level.retain(|_| {
        let keep = reached[i];
        i += 1;
        keep
    });
}

/// An out-of-line private helper called exclusively from one named code
/// section has that section's lifetime. Escaping functions and helpers
/// shared across sections must keep their original placement.
pub(crate) fn place_private_helpers(program: &mut TackyProgram) {
    let mut sections = HashMap::new();
    let mut private = HashSet::new();
    let mut escaped = HashSet::new();
    let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
    for item in &program.top_level {
        match item {
            TackyTopLevel::StaticVar(s) => {
                if let Some((attr, name)) = SymbolAttribute::from_marker(&s.name) {
                    match attr {
                        SymbolAttribute::Section(section) => {
                            sections.insert(name, section);
                        }
                        SymbolAttribute::Used | SymbolAttribute::Weak => {
                            escaped.insert(name.to_string());
                        }
                        _ => {}
                    }
                }
                for init in &s.init_values {
                    static_init_references(init, &mut |n| {
                        escaped.insert(n.to_string());
                    });
                }
            }
            TackyTopLevel::Alias { target, .. } => {
                escaped.insert(target.clone());
            }
            TackyTopLevel::Function(f) => {
                if !f.global {
                    private.insert(f.name.as_str());
                }
                for i in &f.body {
                    match i {
                        TackyInstr::GetAddress {
                            src: TackyVal::Var(n),
                            ..
                        } => {
                            escaped.insert(n.clone());
                        }
                        TackyInstr::FunCall {
                            name,
                            indirect: false,
                            ..
                        } => {
                            callers.entry(name).or_default().push(&f.name);
                        }
                        _ => {}
                    }
                }
            }
            TackyTopLevel::StaticConstant(c) => static_init_references(&c.init, &mut |n| {
                escaped.insert(n.to_string());
            }),
        }
    }
    let mut markers = Vec::new();
    loop {
        let before = sections.len();
        for (&callee, uses) in &callers {
            if !private.contains(callee)
                || sections.contains_key(callee)
                || escaped.contains(callee)
            {
                continue;
            }
            let Some(section) = sections.get(uses[0]) else {
                continue;
            };
            if !section.split('.').any(|part| part == "text")
                || !uses
                    .iter()
                    .all(|caller| sections.get(caller) == Some(section))
            {
                continue;
            }
            let section = section.clone();
            sections.insert(callee, section.clone());
            markers.push(TackyTopLevel::StaticVar(TackyStaticVar {
                name: SymbolAttribute::Section(section).marker_name(callee),
                global: false,
                thread_local: false,
                alignment: 1,
                init_values: vec![],
                tentative: false,
            }));
        }
        if sections.len() == before {
            break;
        }
    }
    program.top_level.extend(markers);
}
