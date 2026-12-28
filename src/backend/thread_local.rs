//! Thread-local objects on x86-64 macOS, which have no address that an
//! instruction could use as an operand.
use crate::optimize::instr_utils::{
    for_each_instr_defined_var, for_each_instr_name_mut, for_each_instr_source_var,
};
use crate::types::*;
use std::collections::HashMap;

/// Accesses thread-local scalars by way of their address, which is computed
/// at most once in a block.
pub(crate) fn lower(program: &mut TackyProgram) {
    if program.thread_local_vars.is_empty() {
        return;
    }
    let types: HashMap<String, CType> = program
        .thread_local_vars
        .iter()
        .filter(|name| !program.array_sizes.contains_key(*name))
        .filter_map(|name| Some((name.clone(), *program.symbol_types.get(name)?)))
        .filter(|(_, ty)| !matches!(ty, CType::Struct | CType::Void))
        .collect();
    let mut count = 0;
    let symbols = &mut program.symbol_types;
    let mut temporary = |ty: CType| {
        let name = format!("__rnqcc_tls.{count}");
        count += 1;
        symbols.insert(name.clone(), ty);
        name
    };
    for item in &mut program.top_level {
        let TackyTopLevel::Function(function) = item else {
            continue;
        };
        let mut addresses: HashMap<String, String> = HashMap::new();
        let mut body = Vec::with_capacity(function.body.len());
        for mut instr in std::mem::take(&mut function.body) {
            if matches!(instr, TackyInstr::Label(_)) {
                addresses.clear();
            }
            if matches!(
                instr,
                TackyInstr::GetAddress { .. }
                    | TackyInstr::CopyStruct { .. }
                    | TackyInstr::SourceLine(_)
            ) {
                body.push(instr);
                continue;
            }
            let mut read = Vec::new();
            let mut written = Vec::new();
            for_each_instr_source_var(&instr, |name| {
                if types.contains_key(name) {
                    read.push(name.to_string());
                }
            });
            for_each_instr_defined_var(&instr, |name| {
                if types.contains_key(name) {
                    written.push(name.to_string());
                }
            });
            let mut values: HashMap<String, String> = HashMap::new();
            let mut stores = Vec::new();
            for name in read.iter().chain(&written) {
                if values.contains_key(name) {
                    continue;
                }
                let address = match addresses.get(name) {
                    Some(address) => address.clone(),
                    None => {
                        let address = temporary(CType::Pointer);
                        body.push(TackyInstr::GetAddress {
                            src: TackyVal::Var(name.clone()),
                            dst: TackyVal::Var(address.clone()),
                        });
                        addresses.insert(name.clone(), address.clone());
                        address
                    }
                };
                let value = temporary(types[name]);
                if read.contains(name) {
                    body.push(TackyInstr::Load {
                        volatile: false,
                        src_ptr: TackyVal::Var(address.clone()),
                        dst: TackyVal::Var(value.clone()),
                    });
                }
                if written.contains(name) {
                    stores.push(TackyInstr::Store {
                        volatile: false,
                        src: TackyVal::Var(value.clone()),
                        dst_ptr: TackyVal::Var(address),
                    });
                }
                values.insert(name.clone(), value);
            }
            if !values.is_empty() {
                for_each_instr_name_mut(&mut instr, &mut |name| {
                    if let Some(value) = values.get(name) {
                        name.clone_from(value);
                    }
                });
            }
            body.push(instr);
            body.extend(stores);
        }
        function.body = body;
    }
}
