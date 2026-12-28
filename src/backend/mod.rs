pub mod aarch64;
pub(crate) mod bit_count;
pub mod common;
pub(crate) mod dwarf;
pub mod llvm;
pub mod native;
pub mod regalloc;
pub(crate) mod schedule;
pub(crate) mod simd;
pub(crate) mod tail_call;
pub(crate) mod thread_local;
pub mod x86_64;

use crate::types::*;

pub fn codegen(
    program: &TackyProgram,
    target: &Target,
    no_coalescing: bool,
) -> Result<AsmProgram, String> {
    match target.arch {
        Arch::X86_64 => x86_64::codegen::gen(program, target, no_coalescing),
        Arch::AArch64 => aarch64::codegen::gen(program, target, no_coalescing),
        _ => Err(format!(
            "{} requires the cross backend",
            target.triple_name()
        )),
    }
}

pub fn emit(assembly_file: &str, program: &AsmProgram, target: &Target) -> Result<(), String> {
    emit_with_options(assembly_file, program, target, false)
}

pub(crate) fn emit_with_options(
    assembly_file: &str,
    program: &AsmProgram,
    target: &Target,
    kernel_code_model: bool,
) -> Result<(), String> {
    match target.arch {
        Arch::X86_64 => x86_64::emit::emit_with_options(
            assembly_file,
            program,
            target,
            kernel_code_model && *target == Target::x86_64_linux(),
        )
        .map_err(|err| format!("could not write {}: {}", assembly_file, err)),
        Arch::I386 | Arch::Code16 | Arch::Riscv64 => Err(format!(
            "{} requires the cross backend",
            target.triple_name()
        )),
        Arch::AArch64 => aarch64::emit::emit(assembly_file, program, target)
            .map_err(|err| format!("could not write {}: {}", assembly_file, err)),
    }
}
