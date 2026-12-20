//! TACKY lowering for GNU inline asm statements.
//! Continuation of `impl TackyGen` (see mod.rs).

use super::*;
use crate::target::Arch;

/// Operand class requested by a GCC constraint string, after modifiers.
enum ConstraintClass {
    Reg(Option<char>),
    Fp,
    Mem,
    Imm,
    Tied(usize),
}

/// Classify a constraint (without its `=`/`+`/`&` prefix). Register
/// alternatives win over memory and immediates because a register always
/// satisfies them; a pure memory or immediate constraint keeps its class.
fn classify_constraint(constraint: &str, arch: Arch) -> Result<ConstraintClass, String> {
    let body: String = constraint
        .chars()
        .filter(|ch| !matches!(ch, '=' | '+' | '&' | '%' | '?' | '!' | '*' | '#' | ' '))
        .collect();
    if !body.is_empty() && body.chars().all(|ch| ch.is_ascii_digit()) {
        return body
            .parse()
            .map(ConstraintClass::Tied)
            .map_err(|_| format!("invalid asm matching constraint \"{constraint}\""));
    }
    let mut has_reg = false;
    let mut has_fp = false;
    let mut has_mem = false;
    let mut has_imm = false;
    let mut specific = None;
    for ch in body.chars() {
        match (arch, ch) {
            (_, 'r' | 'g' | 'X' | 'p') => has_reg = true,
            (Arch::X86_64, 'a' | 'b' | 'c' | 'd' | 'S' | 'D') => {
                if specific.is_none() {
                    specific = Some(ch);
                }
            }
            (Arch::X86_64, 'q' | 'Q' | 'R' | 'l' | 'U') => has_reg = true,
            (Arch::X86_64, 'x' | 'v' | 'Y') => has_fp = true,
            (Arch::AArch64, 'w' | 'x' | 'y') => has_fp = true,
            (Arch::AArch64, 'Q' | 'U' | 'm' | 'o' | 'V' | 'Z')
            | (Arch::X86_64, 'm' | 'o' | 'V') => has_mem = true,
            (
                _,
                'i' | 'n' | 'I' | 'J' | 'K' | 'L' | 'M' | 'N' | 'O' | 'P' | 'e' | 's' | 'E' | 'F',
            ) => has_imm = true,
            (Arch::X86_64, 'Z' | 'G' | 'C') => has_imm = true,
            (_, 'f' | 't' | 'u') => {
                return Err(format!(
                    "unsupported inline asm constraint \"{constraint}\" (x87 stack registers)"
                ))
            }
            _ => {}
        }
    }
    Ok(if let Some(letter) = specific {
        ConstraintClass::Reg(Some(letter))
    } else if has_reg {
        ConstraintClass::Reg(None)
    } else if has_fp {
        ConstraintClass::Fp
    } else if has_mem {
        ConstraintClass::Mem
    } else if has_imm {
        ConstraintClass::Imm
    } else {
        return Err(format!(
            "unsupported inline asm constraint \"{constraint}\""
        ));
    })
}

impl TackyGen {
    pub(super) fn emit_inline_asm(&mut self, asm: InlineAsmStatement) -> TackyResult<()> {
        if !asm.labels.is_empty() {
            return Err("asm goto is not supported".to_string());
        }
        let arch = self.target.arch;
        let num_outputs = asm.outputs.len();
        let mut operands: Vec<TackyAsmOperand> = Vec::with_capacity(num_outputs + asm.inputs.len());
        // Outputs that must be stored through a pointer after the asm runs.
        let mut write_backs: Vec<(TackyVal, TackyVal)> = Vec::new();
        // `+` outputs become an extra input tied to the output.
        let mut tied_inputs: Vec<TackyAsmOperand> = Vec::new();

        for (index, output) in asm.outputs.into_iter().enumerate() {
            let read_write = output.constraint.contains('+');
            if !output.constraint.contains('=') && !read_write {
                return Err(format!(
                    "asm output operand constraint \"{}\" lacks '='",
                    output.constraint
                ));
            }
            let early_clobber = output.constraint.contains('&');
            match classify_constraint(&output.constraint, arch)? {
                ConstraintClass::Mem => {
                    let address = self.emit_asm_operand_address(output.expr)?;
                    operands.push(TackyAsmOperand {
                        name: output.name,
                        kind: TackyAsmOperandKind::Mem,
                        val: address,
                        tied_to: None,
                        early_clobber,
                    });
                }
                ConstraintClass::Imm | ConstraintClass::Tied(_) => {
                    return Err(format!(
                        "invalid asm output constraint \"{}\"",
                        output.constraint
                    ))
                }
                class => {
                    let kind = match class {
                        ConstraintClass::Fp => TackyAsmOperandKind::Fp,
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg { specific },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&output.expr);
                    if !(ft.is_scalar() || ft.is_pointer()) {
                        return Err("asm output operand must have scalar type".to_string());
                    }
                    let current = if read_write {
                        Some(self.emit_exp(output.expr.clone())?.0)
                    } else {
                        None
                    };
                    let dst = match &output.expr {
                        Exp::Var(name) if !self.array_sizes.contains_key(name) => {
                            TackyVal::Var(name.clone())
                        }
                        _ => {
                            let address = self.emit_asm_operand_address(output.expr)?;
                            let tmp = self.fresh_tmp(ft.to_ctype());
                            write_backs.push((tmp.clone(), address));
                            tmp
                        }
                    };
                    if let Some(current) = current {
                        tied_inputs.push(TackyAsmOperand {
                            name: None,
                            kind,
                            val: current,
                            tied_to: Some(index),
                            early_clobber: false,
                        });
                    }
                    operands.push(TackyAsmOperand {
                        name: output.name,
                        kind,
                        val: dst,
                        tied_to: None,
                        early_clobber,
                    });
                }
            }
        }

        for input in asm.inputs {
            let operand = match classify_constraint(&input.constraint, arch)? {
                ConstraintClass::Tied(target) => {
                    let Some(output) = operands.get(target).filter(|_| target < num_outputs) else {
                        return Err(format!(
                            "asm matching constraint \"{}\" does not name an output",
                            input.constraint
                        ));
                    };
                    let kind = output.kind;
                    let (val, _) = self.emit_exp(input.expr)?;
                    TackyAsmOperand {
                        name: input.name,
                        kind,
                        val,
                        tied_to: Some(target),
                        early_clobber: false,
                    }
                }
                ConstraintClass::Mem => TackyAsmOperand {
                    name: input.name,
                    kind: TackyAsmOperandKind::Mem,
                    val: self.emit_asm_operand_address(input.expr)?,
                    tied_to: None,
                    early_clobber: false,
                },
                ConstraintClass::Imm => {
                    let constant = eval_static_integer_constant_exp_with_context(
                        &input.expr,
                        &self.struct_defs,
                        &self.full_types,
                    )
                    .ok_or_else(|| {
                        format!(
                            "asm operand with constraint \"{}\" requires an integer constant",
                            input.constraint
                        )
                    })?;
                    TackyAsmOperand {
                        name: input.name,
                        kind: TackyAsmOperandKind::Imm,
                        val: TackyVal::Constant(constant.value as i64),
                        tied_to: None,
                        early_clobber: false,
                    }
                }
                class => {
                    let kind = match class {
                        ConstraintClass::Fp => TackyAsmOperandKind::Fp,
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg { specific },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&input.expr);
                    let (val, _) = self.emit_exp(input.expr)?;
                    if !(ft.is_scalar() || ft.is_pointer()) && !matches!(ft, FullType::Array { .. })
                    {
                        return Err("asm input operand must have scalar type".to_string());
                    }
                    TackyAsmOperand {
                        name: input.name,
                        kind,
                        val,
                        tied_to: None,
                        early_clobber: false,
                    }
                }
            };
            operands.push(operand);
        }
        operands.extend(tied_inputs);

        self.emit(TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
            template: asm.template,
            operands,
            num_outputs,
            clobbers: asm.clobbers,
            basic: asm.basic,
        })));
        for (value, address) in write_backs {
            self.emit(TackyInstr::Store {
                src: value,
                dst_ptr: address,
            });
        }
        Ok(())
    }

    /// Address of an asm memory operand (or of a non-variable output). A
    /// non-lvalue is first materialized in a temporary.
    fn emit_asm_operand_address(&mut self, exp: Exp) -> TackyResult<TackyVal> {
        let is_lvalue = matches!(
            exp,
            Exp::Var(_)
                | Exp::Unary(UnaryOp::Deref, _)
                | Exp::Subscript(_, _)
                | Exp::Dot(_, _)
                | Exp::Arrow(_, _)
        );
        if is_lvalue {
            let (address, _) = self.emit_exp(Exp::Unary(UnaryOp::AddrOf, Box::new(exp)))?;
            return Ok(address);
        }
        let ft = self.typeof_exp(&exp);
        let (value, _) = self.emit_exp(exp)?;
        let tmp = self.fresh_tmp(ft.to_ctype());
        self.emit(TackyInstr::Copy {
            src: value,
            dst: tmp.clone(),
        });
        let address = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::GetAddress {
            src: tmp,
            dst: address.clone(),
        });
        Ok(address)
    }
}
