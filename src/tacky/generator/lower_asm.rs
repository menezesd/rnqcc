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
            (Arch::AArch64, 'w'..='y') => has_fp = true,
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

// Funnel the asm exits through a hidden integer output. This lets the normal
// backend restore clobbered registers and commit all outputs on *every* edge.
// The subsequent C gotos use the usual scope cleanup and CFG machinery.
fn goto_template(
    template: &str,
    arch: Arch,
    operands: &[TackyAsmOperand],
    outputs: usize,
    labels: &[String],
) -> TackyResult<String> {
    use crate::backend::common::{parse_inline_asm_template, TemplatePiece};
    use std::fmt::Write;
    let mut names: Vec<_> = operands.iter().map(|o| o.name.clone()).collect();
    names.extend(labels.iter().map(|name| {
        Some(
            name.split_once(".local.")
                .map_or(name.as_str(), |(original, _)| original)
                .to_owned(),
        )
    }));
    let mut result = String::new();
    for piece in parse_inline_asm_template(template, &names)? {
        match piece {
            TemplatePiece::Text(s) => result.push_str(&s.replace('%', "%%")),
            TemplatePiece::UniqueId => result.push_str("%="),
            TemplatePiece::Operand { modifier, index } if index >= operands.len() => {
                if !matches!(modifier, None | Some('l')) {
                    return Err("asm goto label requires the %l modifier".into());
                }
                write!(result, "Lrnqcc_exit_%=_{}", index - operands.len() + 1).unwrap();
            }
            TemplatePiece::Operand { modifier, index } => {
                if modifier == Some('l') {
                    return Err("asm goto %l must refer to a label".into());
                }
                result.push('%');
                if let Some(m) = modifier {
                    result.push(m);
                }
                write!(result, "{}", index + usize::from(index >= outputs)).unwrap();
            }
        }
    }
    for edge in 0..=labels.len() {
        if edge != 0 {
            write!(result, "\nLrnqcc_exit_%=_{edge}:").unwrap();
        }
        match arch {
            Arch::AArch64 => {
                write!(result, "\n\tmov %w{outputs}, #{edge}\n\tb Lrnqcc_done_%=").unwrap()
            }
            Arch::X86_64 => write!(
                result,
                "\n\tmovl ${edge}, %k{outputs}\n\tjmp Lrnqcc_done_%="
            )
            .unwrap(),
        }
    }
    result.push_str("\nLrnqcc_done_%=:");
    Ok(result)
}

impl TackyGen {
    pub(super) fn emit_inline_asm(&mut self, asm: InlineAsmStatement) -> TackyResult<()> {
        let arch = self.target.arch;
        let num_outputs = asm.outputs.len();
        let mut template = asm.template;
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
            let class = if let Some(cc) = output.constraint.strip_prefix("=@cc") {
                // A flag output has no placeholder in the user template. Read
                // the flags before any write-back or register restoration.
                let ty = self.typeof_exp(&output.expr).to_ctype();
                if arch != Arch::X86_64
                    || !asm.labels.is_empty()
                    || !matches!(
                        cc,
                        "a" | "ae"
                            | "b"
                            | "be"
                            | "c"
                            | "e"
                            | "g"
                            | "ge"
                            | "l"
                            | "le"
                            | "na"
                            | "nae"
                            | "nb"
                            | "nbe"
                            | "nc"
                            | "ne"
                            | "ng"
                            | "nge"
                            | "nl"
                            | "nle"
                            | "no"
                            | "np"
                            | "ns"
                            | "nz"
                            | "o"
                            | "p"
                            | "pe"
                            | "po"
                            | "s"
                            | "z"
                    )
                    || ty.is_floating()
                    || matches!(ty, CType::Pointer | CType::Void | CType::Struct)
                    || ty.size() > 8
                {
                    return Err(format!(
                        "unsupported asm flag output \"{}\"",
                        output.constraint
                    ));
                }
                template.push_str(&format!("\nset{cc} %b{index}"));
                if ty.size() > 1 {
                    // A 32-bit write also zeroes the upper half of a 64-bit register.
                    template.push_str(&format!("\nmovzbl %b{index}, %k{index}"));
                }
                ConstraintClass::Reg(None)
            } else {
                classify_constraint(&output.constraint, arch)?
            };
            match class {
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
                        ConstraintClass::Reg(None)
                            if read_write
                                && matches!(&output.expr, Exp::Var(n) if self.stack_pointer_vars.contains(n)) =>
                        {
                            TackyAsmOperandKind::StackPointer
                        }
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg { specific },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&output.expr);
                    if !(ft.is_scalar() || ft.is_pointer()) {
                        return Err("asm output operand must have scalar type".to_string());
                    }
                    let dst = match &output.expr {
                        Exp::Var(name) if !self.array_sizes.contains_key(name) => {
                            TackyVal::Var(name.clone())
                        }
                        _ => {
                            let address = self.emit_asm_operand_address(output.expr)?;
                            let tmp = self.fresh_tmp(ft.to_ctype());
                            // A read-write lvalue such as a[i++] is evaluated
                            // once, before either edge of an asm goto.
                            if read_write {
                                self.emit(TackyInstr::Load {
                                    src_ptr: address.clone(),
                                    dst: tmp.clone(),
                                });
                            }
                            write_backs.push((tmp.clone(), address));
                            tmp
                        }
                    };
                    if read_write {
                        tied_inputs.push(TackyAsmOperand {
                            name: None,
                            kind,
                            val: dst.clone(),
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
            let class = if let Some(name) = input
                .constraint
                .strip_prefix('[')
                .and_then(|c| c.strip_suffix(']'))
            {
                let index = operands[..num_outputs]
                    .iter()
                    .position(|op| op.name.as_deref() == Some(name))
                    .ok_or_else(|| {
                        format!("asm matching constraint names unknown output '{name}'")
                    })?;
                ConstraintClass::Tied(index)
            } else {
                classify_constraint(&input.constraint, arch)?
            };
            let operand = match class {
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
                    );
                    // Inline wrappers can receive the required constant from a caller.
                    // Keep the operand until we know which wrappers are reachable.
                    let val = if let Some(constant) = constant {
                        TackyVal::Constant(constant.value)
                    } else {
                        self.emit_exp(input.expr)?.0
                    };
                    TackyAsmOperand {
                        name: input.name,
                        kind: if input.constraint == "i"
                            && self.target.os == TargetOs::Linux
                            && arch == Arch::X86_64
                        {
                            TackyAsmOperandKind::Relocatable
                        } else {
                            TackyAsmOperandKind::Imm
                        },
                        val,
                        tied_to: None,
                        early_clobber: false,
                    }
                }
                class => {
                    let kind = match class {
                        ConstraintClass::Fp => TackyAsmOperandKind::Fp,
                        // A "p" input supplies the effective address itself.
                        // Unlike "m", it is already a pointer, so no lvalue
                        // address calculation is needed before formatting it.
                        ConstraintClass::Reg(None)
                            if arch == Arch::X86_64 && input.constraint == "p" =>
                        {
                            TackyAsmOperandKind::Mem
                        }
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg { specific },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&input.expr);
                    let (mut val, ty) = self.emit_exp(input.expr)?;
                    // A general register constraint requests the representation,
                    // not a numeric conversion. Materialize a same-width load.
                    if matches!(kind, TackyAsmOperandKind::Reg { .. })
                        && matches!(ty, CType::Float | CType::Double)
                    {
                        let slot = self.fresh_tmp(ty);
                        self.emit(TackyInstr::Copy {
                            src: val,
                            dst: slot.clone(),
                        });
                        let ptr = self.fresh_tmp(CType::Pointer);
                        self.emit(TackyInstr::GetAddress {
                            src: slot,
                            dst: ptr.clone(),
                        });
                        val = self.fresh_tmp(if ty == CType::Float {
                            CType::UInt
                        } else {
                            CType::ULong
                        });
                        self.emit(TackyInstr::Load {
                            src_ptr: ptr,
                            dst: val.clone(),
                        });
                    }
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

        let mut num_outputs = num_outputs;
        let selector = if asm.labels.is_empty() {
            None
        } else {
            template = goto_template(&template, arch, &operands, num_outputs, &asm.labels)?;
            let dst = self.fresh_tmp(CType::Int);
            operands.insert(
                num_outputs,
                TackyAsmOperand {
                    name: None,
                    kind: TackyAsmOperandKind::Reg { specific: None },
                    val: dst.clone(),
                    tied_to: None,
                    early_clobber: false,
                },
            );
            num_outputs += 1;
            Some(dst)
        };
        self.emit(TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
            template,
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
        if let Some(selector) = selector {
            for (i, label) in asm.labels.into_iter().enumerate() {
                let next = self.fresh_label("asm_fallthrough");
                let taken = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Equal,
                    left: selector.clone(),
                    right: TackyVal::Constant(i as i64 + 1),
                    dst: taken.clone(),
                });
                self.emit(TackyInstr::JumpIfZero(taken, next.clone()));
                self.emit_statement(Statement::Goto(label))?;
                self.emit(TackyInstr::Label(next));
            }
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
