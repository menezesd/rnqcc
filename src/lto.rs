//! Joins translation units so that they can be optimized together.
//!
//! The names that the front end makes unique are numbered from a different
//! start in each unit. What is left to do is to give file-scope statics that
//! share a name different ones, to match declarations with definitions in
//! other units, and to drop repeated declarations.
//!
//! Whatever has no obvious meaning is an error. The units are then compiled on
//! their own, and the linker reports any mistake in the program.

use crate::optimize::instr_utils::for_each_instr_name_mut;
use crate::parse::OptimizationFacts;
use crate::tacky::generator::{asm_references, InlineInfo};
use crate::types::*;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A translation unit after the front end.
pub(crate) struct Unit {
    pub program: TackyProgram,
    pub inline: InlineInfo,
    pub facts: OptimizationFacts,
    pub debug_files: indexmap::IndexSet<String>,
}

/// Distance between the first numbers of two units.
pub(crate) const UNIT_IDS: usize = 1 << 28;

const TOPLEVEL_ASM: &str = "__rnqcc_toplevel_asm_";

fn item_name(item: &mut TackyTopLevel) -> &mut String {
    match item {
        TackyTopLevel::Function(function) => &mut function.name,
        TackyTopLevel::StaticVar(var) => &mut var.name,
        TackyTopLevel::StaticConstant(constant) => &mut constant.name,
        TackyTopLevel::Alias { name, .. } => name,
    }
}

/// Whether the item describes another symbol, or is assembly text.
fn is_marker(name: &str) -> bool {
    name.starts_with(TOPLEVEL_ASM) || SymbolAttribute::from_marker(name).is_some()
}

/// Visits the names in an item, except for what is written in assembly.
fn for_each_name_mut(item: &mut TackyTopLevel, f: &mut impl FnMut(&mut String)) {
    let init = |init: &mut StaticInit, f: &mut dyn FnMut(&mut String)| match init {
        StaticInit::PointerInit(name) | StaticInit::PointerInitOffset(name, _) => f(name),
        StaticInit::LabelDiffInit(left, right, _) => {
            f(left);
            f(right);
        }
        _ => {}
    };
    let name = item_name(item);
    if let Some((_, symbol)) = SymbolAttribute::from_marker(name) {
        let mut symbol = symbol.to_string();
        let prefix = name.len() - symbol.len();
        f(&mut symbol);
        name.truncate(prefix);
        name.push_str(&symbol);
    } else {
        f(name);
    }
    match item {
        TackyTopLevel::Function(function) => {
            for instr in &mut function.body {
                for_each_instr_name_mut(instr, f);
            }
        }
        TackyTopLevel::StaticVar(var) => var.init_values.iter_mut().for_each(|i| init(i, f)),
        TackyTopLevel::StaticConstant(constant) => init(&mut constant.init, f),
        TackyTopLevel::Alias { target, .. } => f(target),
    }
}

fn for_each_asm_word(item: &TackyTopLevel, f: &mut impl FnMut(&str)) {
    match item {
        TackyTopLevel::Function(function) => {
            for instr in &function.body {
                if let TackyInstr::InlineAsm(asm) = instr {
                    asm_references(&asm.template, f);
                }
            }
        }
        TackyTopLevel::StaticVar(var) if var.name.starts_with(TOPLEVEL_ASM) => {
            for init in &var.init_values {
                if let StaticInit::StringInit(text, _) = init {
                    asm_references(text, f);
                }
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct Names {
    /// Defined in the unit, and whether other units can see it.
    defined: HashMap<String, bool>,
    mentioned: HashSet<String>,
}

impl Names {
    fn of(unit: &mut Unit) -> Self {
        let mut names = Self::default();
        for item in &mut unit.program.top_level {
            let global = match item {
                TackyTopLevel::Function(function) => function.global,
                TackyTopLevel::StaticVar(var) => var.global,
                TackyTopLevel::StaticConstant(_) => false,
                TackyTopLevel::Alias { .. } => true,
            };
            let name = item_name(item).clone();
            if !is_marker(&name) {
                names.defined.insert(name, global);
            }
            for_each_name_mut(item, &mut |name| {
                if !names.mentioned.contains(name) {
                    names.mentioned.insert(name.clone());
                }
            });
        }
        names
            .mentioned
            .extend(unit.program.extern_vars.iter().cloned());
        names
    }

    fn is_private(&self, name: &str) -> bool {
        self.defined.get(name) == Some(&false)
    }
}

fn rename_set(set: &mut HashSet<String>, renames: &HashMap<String, String>) {
    for (old, new) in renames {
        if set.remove(old) {
            set.insert(new.clone());
        }
    }
}

fn rename_keys<V>(map: &mut indexmap::IndexMap<String, V>, renames: &HashMap<String, String>) {
    for (old, new) in renames {
        if let Some(value) = map.swap_remove(old) {
            map.insert(new.clone(), value);
        }
    }
}

fn rename(unit: &mut Unit, renames: &HashMap<String, String>) -> Result<(), String> {
    if renames.is_empty() {
        return Ok(());
    }
    let mut in_asm = None;
    for item in &mut unit.program.top_level {
        for_each_asm_word(item, &mut |word| {
            if renames.contains_key(word) {
                in_asm = Some(word.to_string());
            }
        });
        for_each_name_mut(item, &mut |name| {
            if let Some(new) = renames.get(name) {
                name.clone_from(new);
            }
        });
    }
    if let Some(name) = in_asm {
        return Err(format!(
            "assembly refers to '{name}', which several files define"
        ));
    }
    let program = &mut unit.program;
    rename_set(&mut program.global_vars, renames);
    rename_set(&mut program.extern_vars, renames);
    rename_set(&mut program.thread_local_vars, renames);
    rename_keys(&mut program.symbol_types, renames);
    rename_keys(&mut program.object_types, renames);
    rename_keys(&mut program.symbol_alignments, renames);
    rename_keys(&mut program.short_vectors, renames);
    rename_keys(&mut program.array_sizes, renames);
    for (old, new) in renames {
        if let Some(tag) = program.var_struct_tags.remove(old) {
            program.var_struct_tags.insert(new.clone(), tag);
        }
    }
    unit.inline.rename(renames);
    for set in [
        &mut unit.facts.inline_definitions,
        &mut unit.facts.readonly_functions,
        &mut unit.facts.constant_arrays,
        &mut unit.facts.readonly_objects,
        &mut unit.facts.volatile_functions,
    ] {
        rename_set(set, renames);
    }
    Ok(())
}

/// Adds what is known about the names of a unit. The unit that defines an
/// object knows best, as others may have declared an incomplete type.
fn add_metadata<V>(
    into: &mut indexmap::IndexMap<String, V>,
    from: indexmap::IndexMap<String, V>,
    names: &Names,
) {
    for (name, value) in from {
        if names.defined.contains_key(&name) || !into.contains_key(&name) {
            into.insert(name, value);
        }
    }
}

/// Joins `units`. Each comes with the assembler names it declared.
/// `whole_program` says that no other object refers to their symbols.
pub(crate) fn merge(
    units: Vec<(Unit, BTreeMap<String, String>)>,
    whole_program: bool,
) -> Result<(Unit, BTreeMap<String, String>), String> {
    let (mut units, mut labels): (Vec<_>, Vec<_>) = units.into_iter().unzip();
    let mut all_names: Vec<Names> = units.iter_mut().map(Names::of).collect();
    let mut users: HashMap<String, usize> = HashMap::new();
    for name in all_names.iter().flat_map(|names| &names.mentioned) {
        *users.entry(name.clone()).or_default() += 1;
    }

    for (index, unit) in units.iter_mut().enumerate() {
        let names = &mut all_names[index];
        let renames: HashMap<String, String> = names
            .mentioned
            .iter()
            .filter(|name| {
                users[*name] > 1 && (names.is_private(name) || name.starts_with(TOPLEVEL_ASM))
            })
            .map(|name| (name.clone(), format!("{name}.lto.{index}")))
            .collect();
        rename(unit, &renames)?;
        for (old, new) in &renames {
            if let Some(global) = names.defined.remove(old) {
                names.defined.insert(new.clone(), global);
            }
            names.mentioned.remove(old);
            names.mentioned.insert(new.clone());
            if let Some(label) = labels[index].remove(old) {
                labels[index].insert(new.clone(), label);
            }
        }
    }

    // A name must mean the same in every unit that uses it.
    let mut all_labels = BTreeMap::new();
    let mut types: HashMap<&str, CType> = HashMap::new();
    for ((unit, names), unit_labels) in units.iter().zip(&all_names).zip(&labels) {
        for name in names
            .mentioned
            .iter()
            .filter(|name| users.get(*name) > Some(&1))
        {
            let label = unit_labels.get(name);
            if labels.iter().zip(&all_names).any(|(other, other_names)| {
                other_names.mentioned.contains(name) && other.get(name) != label
            }) {
                return Err(format!("'{name}' has different assembler names"));
            }
            if let Some(&ty) = unit.program.symbol_types.get(name) {
                if *types.entry(name).or_insert(ty) != ty {
                    return Err(format!("'{name}' is declared with different types"));
                }
            }
        }
        all_labels.extend(unit_labels.clone());
    }
    drop(types);

    let mut units = units.into_iter().zip(&all_names);
    let (mut result, _) = units.next().ok_or("no translation units")?;
    for (unit, names) in units {
        let Unit {
            program,
            inline,
            facts,
            debug_files,
        } = unit;
        let into = &mut result.program;
        into.top_level.extend(program.top_level);
        into.global_vars.extend(program.global_vars);
        into.extern_vars.extend(program.extern_vars);
        into.thread_local_vars.extend(program.thread_local_vars);
        into.struct_defs.extend(program.struct_defs);
        add_metadata(&mut into.symbol_types, program.symbol_types, names);
        add_metadata(&mut into.object_types, program.object_types, names);
        add_metadata(
            &mut into.symbol_alignments,
            program.symbol_alignments,
            names,
        );
        add_metadata(&mut into.short_vectors, program.short_vectors, names);
        add_metadata(&mut into.array_sizes, program.array_sizes, names);
        for (name, tag) in program.var_struct_tags {
            if names.defined.contains_key(&name) || !into.var_struct_tags.contains_key(&name) {
                into.var_struct_tags.insert(name, tag);
            }
        }
        result.inline.merge(inline);
        let known = &mut result.facts;
        known.inline_definitions.extend(facts.inline_definitions);
        known.readonly_functions.extend(facts.readonly_functions);
        known.constant_arrays.extend(facts.constant_arrays);
        known.readonly_objects.extend(facts.readonly_objects);
        known.volatile_functions.extend(facts.volatile_functions);
        result.debug_files.extend(debug_files);
    }
    join_definitions(&mut result.program)?;
    if whole_program {
        make_private(&mut result.program, &mut result.inline);
    }
    Ok((result, all_labels))
}

fn join_definitions(program: &mut TackyProgram) -> Result<(), String> {
    let mut defined: HashMap<String, usize> = HashMap::new();
    let mut kept: Vec<TackyTopLevel> = Vec::with_capacity(program.top_level.len());
    for mut item in std::mem::take(&mut program.top_level) {
        let name = item_name(&mut item).clone();
        let Some(&earlier) = defined.get(&name) else {
            defined.insert(name, kept.len());
            kept.push(item);
            continue;
        };
        if is_marker(&name) {
            continue;
        }
        // `int x;` may be repeated in every file.
        match (&mut kept[earlier], item) {
            (TackyTopLevel::StaticVar(old), TackyTopLevel::StaticVar(new))
                if old.tentative || new.tentative =>
            {
                let size = |var: &TackyStaticVar| -> usize {
                    var.init_values.iter().map(StaticInit::byte_size).sum()
                };
                if size(old) != size(&new) {
                    return Err(format!("'{name}' has different sizes"));
                }
                let alignment = old.alignment.max(new.alignment);
                if old.tentative {
                    *old = new;
                }
                old.alignment = alignment;
            }
            _ => return Err(format!("'{name}' is defined twice")),
        }
    }
    program.top_level = kept;
    // Weak definitions may still be replaced by another object.
    let weak = marked(program, |attribute| {
        matches!(attribute, SymbolAttribute::Weak)
    });
    program
        .extern_vars
        .retain(|name| !defined.contains_key(name) || weak.contains(name));
    Ok(())
}

fn marked(program: &TackyProgram, wanted: impl Fn(&SymbolAttribute) -> bool) -> HashSet<String> {
    program
        .top_level
        .iter()
        .filter_map(|item| {
            let TackyTopLevel::StaticVar(var) = item else {
                return None;
            };
            let (attribute, name) = SymbolAttribute::from_marker(&var.name)?;
            wanted(&attribute).then(|| name.to_string())
        })
        .collect()
}

/// Functions that a program may define for the C library to call.
const REPLACEABLE: [&str; 12] = [
    "aligned_alloc",
    "calloc",
    "cfree",
    "free",
    "main",
    "malloc",
    "malloc_usable_size",
    "memalign",
    "posix_memalign",
    "pvalloc",
    "realloc",
    "valloc",
];

/// Lets the optimizer treat all symbols of the program like statics.
fn make_private(program: &mut TackyProgram, inline: &mut InlineInfo) {
    let mut visible = marked(program, |attribute| {
        !matches!(
            attribute,
            SymbolAttribute::NoInline | SymbolAttribute::Error
        )
    });
    visible.extend(REPLACEABLE.iter().map(ToString::to_string));
    for item in &program.top_level {
        for_each_asm_word(item, &mut |word| {
            visible.insert(word.to_string());
        });
        if let TackyTopLevel::Alias { name, target } = item {
            visible.extend([name.clone(), target.clone()]);
        }
    }
    for item in &mut program.top_level {
        match item {
            TackyTopLevel::Function(function) if !visible.contains(&function.name) => {
                function.global = false;
                inline.add_private(function.name.clone());
            }
            TackyTopLevel::StaticVar(var)
                if !visible.contains(&var.name) && !is_marker(&var.name) =>
            {
                var.global = false;
                var.tentative = false;
            }
            _ => {}
        }
    }
}
