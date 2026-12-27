//! Instruction selection for integer bit counts left by constant propagation.
//! The portable lowering remains available on targets without these operations.
use crate::bit_builtin::BitBuiltinKind as Kind;
use crate::types::*;

pub(crate) fn supported(arch: Arch, kind: Kind) -> bool {
    match kind {
        Kind::Clz | Kind::Ctz | Kind::Ffs => matches!(arch, Arch::AArch64 | Arch::X86_64),
        Kind::Clrsb => arch == Arch::AArch64,
        _ => false,
    }
}

fn template(arch: Arch, kind: Kind, width: i64) -> String {
    match arch {
        Arch::AArch64 => {
            let r = if width == 64 { 'x' } else { 'w' };
            match kind {
                Kind::Clz => format!("clz %{r}0, %{r}1"),
                Kind::Clrsb => format!("cls %{r}0, %{r}1"),
                Kind::Ctz => format!("rbit %{r}0, %{r}1\nclz %{r}0, %{r}0"),
                Kind::Ffs => format!(
                    "cmp %{r}1, #0\nrbit %{r}0, %{r}1\nclz %{r}0, %{r}0\ncsinc %w0, wzr, %w0, eq"
                ),
                _ => unreachable!(),
            }
        }
        Arch::X86_64 => {
            // Baseline x86-64 has BSF and BSR. Handle zero explicitly
            // without requiring the optional LZCNT / TZCNT instructions.
            let (r, s) = if width == 64 { ('q', 'q') } else { ('k', 'l') };
            match kind {
                Kind::Clz => format!("bsr{s} %{r}1, %{r}0\njz 91f\nxorl ${width_minus_one}, %k0\njmp 92f\n91:\nmovl ${width}, %k0\n92:", width_minus_one=width-1),
                Kind::Ctz => format!("bsf{s} %{r}1, %{r}0\njnz 91f\nmovl ${width}, %k0\n91:"),
                Kind::Ffs => format!("bsf{s} %{r}1, %{r}0\njnz 91f\nmovl $-1, %k0\n91:\nincl %k0"),
                _ => unreachable!(),
            }
        }
        _ => unreachable!(),
    }
}

pub(crate) fn lower(program: &mut TackyProgram, arch: Arch) {
    for item in &mut program.top_level {
        let TackyTopLevel::Function(f) = item else {
            continue;
        };
        for instr in &mut f.body {
            let TackyInstr::Unary {
                op: TackyUnaryOp::BitCount(kind, width),
                src,
                dst,
            } = instr
            else {
                continue;
            };
            let operands = [dst.clone(), src.clone()]
                .into_iter()
                .map(|val| TackyAsmOperand {
                    name: None,
                    kind: TackyAsmOperandKind::Reg { specific: None },
                    val,
                    tied_to: None,
                    early_clobber: false,
                })
                .collect();
            *instr = TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
                precise_clobbers: true,
                template: template(arch, *kind, *width),
                operands,
                num_outputs: 1,
                clobbers: vec!["cc".into()],
                basic: false,
            }));
        }
    }
}
