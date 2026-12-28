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
            (Arch::Riscv64, 'm' | 'A') => has_mem = true,
            (Arch::Riscv64, 'f') => has_fp = true,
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
            Arch::Riscv64 => {
                write!(result, "\n\tli %{outputs}, {edge}\n\tj Lrnqcc_done_%=").unwrap()
            }
            Arch::I386 | Arch::Code16 | Arch::X86_64 => write!(
                result,
                "\n\tmovl ${edge}, %k{outputs}\n\tjmp Lrnqcc_done_%="
            )
            .unwrap(),
        }
    }
    result.push_str("\nLrnqcc_done_%=:");
    Ok(result)
}

/// Whether the operands and clobbers describe everything the template changes,
/// so that other values may stay in registers across it. Calls and accesses to
/// the frame keep the conservative treatment of a call, and so do statements
/// that need registers the compiler has to save around them.
fn has_complete_effects(template: &str, clobbers: &[String], operands: &[TackyAsmOperand]) -> bool {
    let word = |c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.');
    let touches_frame = |name: &str| {
        matches!(
            name.trim_start_matches('%').to_ascii_lowercase().as_str(),
            "call"
                | "callq"
                | "lcall"
                | "ret"
                | "retq"
                | "push"
                | "pushq"
                | "pushf"
                | "pushfq"
                | "pop"
                | "popq"
                | "popf"
                | "popfq"
                | "bl"
                | "blr"
                | "br"
                | "eret"
                | "leave"
                | "sp"
                | "wsp"
                | "fp"
                | "lr"
                | "x29"
                | "x30"
                | "w29"
                | "w30"
                | "rsp"
                | "esp"
                | "rbp"
                | "ebp"
                | "rbx"
                | "ebx"
        ) || name.starts_with("blra")
    };
    // Registers named here have to be preserved for the caller.
    let saved = |name: &str| {
        let name = name.trim().trim_start_matches('%');
        let digits = name.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let number = digits.trim_end_matches(['d', 'w', 'b']).parse::<u32>();
        touches_frame(name)
            || matches!(name, "bx" | "bl" | "bh" | "bp")
            || match (name.chars().next(), number) {
                (Some('r'), Ok(n)) => n >= 12,
                (Some('x' | 'w'), Ok(n)) if !name.starts_with("xmm") => n >= 19,
                (Some('v' | 'q' | 'd'), Ok(n)) => (8..16).contains(&n),
                _ => false,
            }
    };
    operands.len() + clobbers.len() <= 10
        && !operands.iter().any(|operand| match operand.kind {
            TackyAsmOperandKind::StackPointer | TackyAsmOperandKind::Symbol(_) => true,
            TackyAsmOperandKind::Reg { specific } => specific == Some('b'),
            _ => false,
        })
        && !template.split(word).any(touches_frame)
        && !clobbers.iter().any(|name| saved(name))
}

impl TackyGen {
    // A general register holds the object representation of a small struct
    // or union. Use exactly the object's width, including for an unaligned
    // member. No reading past the end of an odd-sized aggregate.
    fn asm_register_storage(&self, ft: &FullType, kind: TackyAsmOperandKind) -> Option<CType> {
        if !matches!(kind, TackyAsmOperandKind::Reg { .. })
            || !(ft.is_struct() || matches!(ft.to_ctype(), CType::Float | CType::Double))
        {
            return None;
        }
        Some(match ft.byte_size_with(&self.struct_defs) {
            1 => CType::UChar,
            2 => CType::UShort,
            4 => CType::UInt,
            8 if !self.target.arch.is_ilp32() => CType::ULong,
            _ => return None,
        })
    }

    fn asm_register_input(
        &mut self,
        exp: Exp,
        ft: &FullType,
        kind: TackyAsmOperandKind,
    ) -> TackyResult<TackyVal> {
        if let Some(ty) = self.asm_register_storage(ft, kind) {
            let ptr = self.emit_asm_operand_address(exp)?;
            let dst = self.fresh_tmp(ty);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: dst.clone(),
            });
            Ok(dst)
        } else if ft.is_struct() {
            Err("asm input aggregate must fit a single integer register".into())
        } else {
            Ok(self.emit_exp(exp)?.0)
        }
    }

    pub(super) fn emit_inline_asm(&mut self, asm: InlineAsmStatement) -> TackyResult<()> {
        let arch = if self.target.arch.is_x86() {
            Arch::X86_64
        } else {
            self.target.arch
        };
        let num_outputs = asm.outputs.len();
        let mut template = asm.template;
        let mut operands: Vec<TackyAsmOperand> = Vec::with_capacity(num_outputs + asm.inputs.len());
        // Outputs that must be stored through a pointer after the asm runs.
        let mut write_backs: Vec<(TackyVal, TackyVal)> = Vec::new();
        let mut vector_write_backs = Vec::new();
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
                                && matches!(&output.expr, Exp::Var(n) if self.fixed_pointers.get(n)==Some(&FixedPointer::Stack)) =>
                        {
                            TackyAsmOperandKind::StackPointer
                        }
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg {
                            specific: specific.or_else(|| match &output.expr {
                                Exp::Var(name) => self.asm_registers.get(name).copied(),
                                _ => None,
                            }),
                        },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&output.expr);
                    let vector = arch == Arch::AArch64
                        && kind == TackyAsmOperandKind::Fp
                        && ft.is_vector()
                        && !ft.is_complex()
                        && matches!(ft.byte_size_with(&self.struct_defs), 8 | 16);
                    let repr = self
                        .asm_vector_register(&ft, kind)?
                        .or_else(|| self.asm_register_storage(&ft, kind));
                    if !(ft.is_scalar() || ft.is_pointer() || vector || repr.is_some()) {
                        return Err("asm output operand must have scalar type".to_string());
                    }
                    let dst = match &output.expr {
                        Exp::Var(name)
                            if repr.is_none()
                                && (vector || !self.array_sizes.contains_key(name)) =>
                        {
                            TackyVal::Var(name.clone())
                        }
                        _ if vector => {
                            let address = self.emit_asm_operand_address(output.expr)?;
                            let size = ft.byte_size_with(&self.struct_defs);
                            let tmp = self.fresh_tmp_full(&ft);
                            if read_write {
                                let ptr = self.get_struct_addr(tmp.clone());
                                self.emit_struct_copy_ptr_to_ptr(address.clone(), ptr, size);
                            }
                            vector_write_backs.push((tmp.clone(), address, size));
                            tmp
                        }
                        _ => {
                            let address = self.emit_asm_operand_address(output.expr)?;
                            let tmp = self.fresh_tmp(repr.unwrap_or_else(|| ft.to_ctype()));
                            // A read-write lvalue such as a[i++] is evaluated
                            // once, before either edge of an asm goto.
                            if read_write {
                                self.emit(TackyInstr::Load {
                                    volatile: false,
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
                    let ft = self.typeof_exp(&input.expr);
                    let val = if self.asm_vector_register(&ft, kind)?.is_some() {
                        let (value, _) = self.emit_exp(input.expr)?;
                        self.read_vector(&value)?
                    } else {
                        self.asm_register_input(input.expr, &ft, kind)?
                    };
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
                            && matches!(arch, Arch::X86_64 | Arch::AArch64 | Arch::Riscv64)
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
                        // A "p" input supplies an address, so a register
                        // normally holds the pointer itself. Kernel per-CPU
                        // templates use the memory spelling of that address.
                        ConstraintClass::Reg(None)
                            if arch == Arch::X86_64
                                && self.kernel_code_model
                                && input.constraint == "p" =>
                        {
                            TackyAsmOperandKind::Mem
                        }
                        ConstraintClass::Reg(specific) => TackyAsmOperandKind::Reg {
                            specific: specific.or_else(|| match &input.expr {
                                Exp::Var(name) => self.asm_registers.get(name).copied(),
                                _ => None,
                            }),
                        },
                        _ => unreachable!(),
                    };
                    let ft = self.typeof_exp(&input.expr);
                    let vector = arch == Arch::AArch64
                        && kind == TackyAsmOperandKind::Fp
                        && ft.is_vector()
                        && !ft.is_complex()
                        && matches!(ft.byte_size_with(&self.struct_defs), 8 | 16);
                    if self.asm_vector_register(&ft, kind)?.is_some() {
                        let (value, _) = self.emit_exp(input.expr)?;
                        let val = self.read_vector(&value)?;
                        operands.push(TackyAsmOperand {
                            name: input.name,
                            kind,
                            val,
                            tied_to: None,
                            early_clobber: false,
                        });
                        continue;
                    }
                    if !(ft.is_scalar()
                        || ft.is_pointer()
                        || vector
                        || ft.is_array()
                        || ft.is_struct())
                    {
                        return Err("asm input operand must have scalar type".to_string());
                    }
                    let val = self.asm_register_input(input.expr, &ft, kind)?;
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
        let precise_clobbers =
            !asm.basic && has_complete_effects(&template, &asm.clobbers, &operands);
        self.emit(TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
            precise_clobbers,
            template,
            operands,
            num_outputs,
            clobbers: asm.clobbers,
            basic: asm.basic,
        })));
        for (value, address, size) in vector_write_backs {
            let ptr = self.get_struct_addr(value);
            self.emit_struct_copy_ptr_to_ptr(ptr, address, size);
        }
        for (value, address) in write_backs {
            self.emit(TackyInstr::Store {
                volatile: false,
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

    /// The register type of a vector operand on x86-64.
    fn asm_vector_register(
        &mut self,
        ft: &FullType,
        kind: TackyAsmOperandKind,
    ) -> TackyResult<Option<CType>> {
        if self.target.arch != Arch::X86_64 || kind != TackyAsmOperandKind::Fp {
            return Ok(None);
        }
        if ft.to_ctype() == CType::LongDouble {
            return Err("an asm SSE operand cannot hold a long double".to_string());
        }
        if ft.is_vector() && ft.byte_size_with(&self.struct_defs) == 32 {
            self.wide_registers = self.registers;
        }
        Ok(self.vector_register(ft))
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
        if ft.is_struct() || ft.is_vector() {
            return Ok(self.get_struct_addr(value));
        }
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
