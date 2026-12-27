//! Convert GCC operand references to LLVM's inline assembly syntax. Keep
//! memory operands as addresses so the target can choose addressing modes.
use super::function::{var, Function};
use super::*;
use crate::backend::common::{parse_inline_asm_template, TemplatePiece};

fn template(asm: &TackyInlineAsm) -> Result<(String, HashSet<usize>), String> {
    let mut bytes = HashSet::new();
    if asm.basic {
        return Ok((asm.template.replace('$', "$$"), bytes));
    }
    let names = asm
        .operands
        .iter()
        .map(|o| o.name.clone())
        .collect::<Vec<_>>();
    let mut text = String::new();
    for piece in parse_inline_asm_template(&asm.template, &names)? {
        match piece {
            TemplatePiece::Text(s) => text.push_str(&s.replace('$', "$$")),
            TemplatePiece::UniqueId => {
                text.push('$');
                text.push_str("{:uid}");
            }
            TemplatePiece::Operand { modifier, index } => {
                if index >= asm.operands.len() {
                    return Err(format!("asm references missing operand {index}"));
                }
                text.push('$');
                if let Some(m) = modifier {
                    if matches!(m, 'b' | 'h') {
                        bytes.insert(index);
                    }
                    write!(text, "{{{index}:{m}}}").unwrap();
                } else {
                    write!(text, "{index}").unwrap();
                }
            }
        }
    }
    Ok((text, bytes))
}

impl Function<'_, '_> {
    pub(super) fn inline_asm(&mut self, asm: &TackyInlineAsm) -> Result<(), String> {
        use TackyAsmOperandKind::*;
        let (text, bytes) = template(asm)?;
        let x86 = self.module.machine.target.arch.is_x86();
        let mut constraints = Vec::new();
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for (i, operand) in asm.operands.iter().enumerate() {
            let out = i < asm.num_outputs;
            let ct = self.ctype(&operand.val);
            let mut constraint = if out {
                if operand.early_clobber {
                    "=&"
                } else {
                    "="
                }
            } else {
                ""
            }
            .to_owned();
            if let Some(idx) = operand.tied_to {
                write!(constraint, "{idx}").unwrap();
            } else {
                constraint.push_str(match operand.kind {
                    Reg {
                        specific: Some('a'),
                    } if x86 => "{ax}",
                    Reg {
                        specific: Some('b'),
                    } if x86 => "{bx}",
                    Reg {
                        specific: Some('c'),
                    } if x86 => "{cx}",
                    Reg {
                        specific: Some('d'),
                    } if x86 => "{dx}",
                    Reg {
                        specific: Some('S'),
                    } if x86 => "{si}",
                    Reg {
                        specific: Some('D'),
                    } if x86 => "{di}",
                    Reg {
                        specific: Some(c @ '0'..='7'),
                    } if !x86 => {
                        // LLVM uses the architectural names x10..x17 for a0..a7.
                        [
                            "{x10}", "{x11}", "{x12}", "{x13}", "{x14}", "{x15}", "{x16}", "{x17}",
                        ][(c as u8 - b'0') as usize]
                    }
                    Reg { specific: Some(c) } => {
                        return Err(format!("unsupported fixed asm register {c}"))
                    }
                    Reg { specific: None } if x86 && (ct.size() == 1 || bytes.contains(&i)) => "q",
                    Reg { specific: None } => "r",
                    Fp if x86 => "x",
                    Fp => "f",
                    // RISC-V AMOs and lr/sc require zero displacement.
                    // The stricter A addressing mode also satisfies m.
                    Mem if !x86 => "*A",
                    Mem => "*m",
                    StackPointer => "{sp}",
                    Imm | Symbol(_) | Relocatable => "i",
                });
            }
            constraints.push(constraint);
            if operand.kind == Mem {
                let ptr = self.pointer(&operand.val);
                inputs.push(format!("ptr elementtype(i8) {ptr}"));
            } else if out {
                outputs.push((ty(ct), &operand.val));
            } else if let Symbol(offset) = operand.kind {
                let name = var(&operand.val)?;
                inputs.push(format!("ptr {}", self.module.pointer(name, offset)));
            } else {
                inputs.push(format!("{} {}", ty(ct), self.read(&operand.val)));
            }
        }
        let mut clobbers = BTreeSet::new();
        if x86 {
            clobbers.extend(["flags", "dirflag", "fpsr"]);
        }
        for reg in &asm.clobbers {
            if reg != "cc" {
                clobbers.insert(reg.trim_start_matches('%'));
            }
        }
        for reg in clobbers {
            constraints.push(format!("~{{{reg}}}"));
        }
        let result = match outputs.as_slice() {
            [] => "void".into(),
            [(t, _)] => t.to_string(),
            _ => format!(
                "{{ {} }}",
                outputs
                    .iter()
                    .map(|(t, _)| *t)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let call = format!(
            "call {result} asm sideeffect \"{}\", \"{}\"({})",
            escape(text.as_bytes()),
            escape(constraints.join(",").as_bytes()),
            inputs.join(", ")
        );
        if outputs.is_empty() {
            self.line(&call);
        } else {
            let v = self.expr(call);
            for (idx, (_, dest)) in outputs.iter().enumerate() {
                let n = if outputs.len() == 1 {
                    v.clone()
                } else {
                    self.expr(format!("extractvalue {result} {v}, {idx}"))
                };
                self.write(n, dest)?;
            }
        }
        Ok(())
    }
}
