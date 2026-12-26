pub mod codegen;
pub mod emit;

fn uses_dynamic_stack(instructions: &[crate::types::AsmInstr]) -> bool {
    instructions.iter().any(|instr| {
        matches!(instr, crate::types::AsmInstr::Call(name, _, _, false, _) if name == "__builtin_alloca")
    })
}
