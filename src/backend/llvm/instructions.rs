use super::function::{var, Function};
use super::*;
use TackyBinaryOp as Op;

fn label(name: &str) -> String {
    format!("\"label.{}\"", escape(name.as_bytes()))
}

fn comparison(op: &Op, ct: CType) -> Option<&'static str> {
    let (signed, unsigned, fp) = match op {
        Op::Equal => ("eq", "eq", "oeq"),
        Op::NotEqual => ("ne", "ne", "une"),
        Op::LessThan => ("slt", "ult", "olt"),
        Op::LessEqual => ("sle", "ule", "ole"),
        Op::GreaterThan => ("sgt", "ugt", "ogt"),
        Op::GreaterEqual => ("sge", "uge", "oge"),
        _ => return None,
    };
    Some(if ct.is_floating() {
        fp
    } else if ct.is_signed() {
        signed
    } else {
        unsigned
    })
}

fn arithmetic(op: &Op, ct: CType) -> Result<&'static str, String> {
    Ok(match op {
        Op::Add if ct.is_floating() => "fadd",
        Op::Sub if ct.is_floating() => "fsub",
        Op::Mul if ct.is_floating() => "fmul",
        Op::Div if ct.is_floating() => "fdiv",
        Op::Add => "add",
        Op::Sub => "sub",
        Op::Mul => "mul",
        Op::Div if ct.is_signed() => "sdiv",
        Op::Div => "udiv",
        Op::Mod if ct.is_signed() => "srem",
        Op::Mod => "urem",
        Op::BitwiseAnd | Op::BitwiseNand => "and",
        Op::BitwiseOr => "or",
        Op::BitwiseXor => "xor",
        Op::ShiftLeft => "shl",
        Op::ShiftRight if ct.is_signed() => "ashr",
        Op::ShiftRight => "lshr",
        _ => return Err(format!("unknown arithmetic op {op:?}")),
    })
}

impl Function<'_, '_> {
    fn binary_type(&self, l: &TackyVal, r: &TackyVal) -> CType {
        let a = self.ctype(l);
        let b = self.ctype(r);
        match (l, r) {
            (TackyVal::Var(_), TackyVal::Constant(_)) => a,
            (TackyVal::Constant(_), TackyVal::Var(_)) => b,
            _ if a == b => a,
            _ => CType::common(a, b),
        }
    }

    fn bool_value(&mut self, flag: String, dst: &TackyVal) -> Result<(), String> {
        let v = self.expr(format!("zext i1 {flag} to {}", ty(self.ctype(dst))));
        self.write(v, dst)
    }

    fn zero_test(&mut self, src: &TackyVal, zero: bool) -> String {
        let ct = self.ctype(src);
        let cmp = match (ct.is_floating(), zero) {
            (true, true) => "fcmp oeq",
            (true, false) => "fcmp une",
            (false, true) => "icmp eq",
            (false, false) => "icmp ne",
        };
        let n = self.read(src);
        self.expr(format!("{cmp} {} {n}, zeroinitializer", ty(ct)))
    }

    fn calculate(&mut self, op: &Op, ct: CType, a: &str, b: &str) -> Result<String, String> {
        let v = self.expr(format!("{} {} {a}, {b}", arithmetic(op, ct)?, ty(ct)));
        if *op == Op::BitwiseNand {
            Ok(self.expr(format!("xor {} {v}, -1", ty(ct))))
        } else {
            Ok(v)
        }
    }

    pub(super) fn instruction(&mut self, inst: &TackyInstr) -> Result<(), String> {
        use TackyInstr::*;
        match inst {
            SourceLine(_) | Nop => {}
            CopyStruct { src_name, dst_name } => {
                if src_name == dst_name {
                    return Ok(());
                }
                let p = self.module.program;
                let size = [dst_name, src_name]
                    .into_iter()
                    .find_map(|n| p.struct_defs.get(p.var_struct_tags.get(n)?).map(|d| d.size))
                    .or_else(|| p.array_sizes.get(dst_name).copied())
                    .ok_or_else(|| format!("missing struct size for {dst_name}"))?;
                let src = self.slot(src_name);
                let dst = self.slot(dst_name);
                // Keep freestanding code independent of the system's memcpy
                // calling convention, especially for i386 -mregparm.
                self.line(&format!("call void @llvm.memcpy.inline.p0.p0.i64(ptr {dst}, ptr {src}, i64 {size}, i1 false)"));
            }
            Return(src) => {
                if self.result == CType::Void {
                    self.line("ret void");
                } else {
                    let v = if self.func.return_type == CType::Struct
                        && matches!(src, TackyVal::Var(_))
                    {
                        let p = self.slot(var(src)?);
                        self.load(&p, self.result)
                    } else {
                        self.as_type(src, self.result)
                    };
                    self.line(&format!("ret {} {v}", ty(self.result)));
                }
                self.terminated = true;
            }
            Unary {
                op: TackyUnaryOp::LogicalNot,
                src,
                dst,
            } => {
                let flag = self.zero_test(src, true);
                self.bool_value(flag, dst)?;
            }
            Unary { op, src, dst } => {
                let ct = self.ctype(dst);
                let n = self.as_type(src, ct);
                let t = ty(ct);
                let v = match op {
                    TackyUnaryOp::Negate if ct.is_floating() => self.expr(format!("fneg {t} {n}")),
                    TackyUnaryOp::Negate => self.expr(format!("sub {t} 0, {n}")),
                    TackyUnaryOp::Complement => self.expr(format!("xor {t} {n}, -1")),
                    _ => unreachable!(),
                };
                self.write(v, dst)?;
            }
            Binary {
                op,
                left,
                right,
                dst,
            } => {
                let ct = self.binary_type(left, right);
                if let Some(cond) = comparison(op, ct) {
                    let a = self.as_type(left, ct);
                    let b = self.as_type(right, ct);
                    let cmp = if ct.is_floating() { "fcmp" } else { "icmp" };
                    let flag = self.expr(format!("{cmp} {cond} {} {a}, {b}", ty(ct)));
                    self.bool_value(flag, dst)?;
                } else {
                    let ct = self.ctype(dst);
                    let a = self.as_type(left, ct);
                    let b = self.as_type(right, ct);
                    let v = self.calculate(op, ct, &a, &b)?;
                    self.write(v, dst)?;
                }
            }
            Copy { src, dst }
            | SignExtend { src, dst }
            | ZeroExtend { src, dst }
            | Truncate { src, dst }
            | IntToDouble { src, dst }
            | IntToFloat { src, dst }
            | UIntToDouble { src, dst }
            | UIntToFloat { src, dst }
            | FloatToInt { src, dst }
            | DoubleToInt { src, dst }
            | DoubleToUInt { src, dst }
            | FloatToUInt { src, dst }
            | FloatToDouble { src, dst }
            | DoubleToFloat { src, dst } => {
                let sign = match inst {
                    SignExtend { .. }
                    | IntToDouble { .. }
                    | IntToFloat { .. }
                    | DoubleToInt { .. }
                    | FloatToInt { .. } => Some(true),
                    ZeroExtend { .. }
                    | UIntToDouble { .. }
                    | UIntToFloat { .. }
                    | DoubleToUInt { .. }
                    | FloatToUInt { .. } => Some(false),
                    _ => None,
                };
                let v = self.convert(src, self.ctype(dst), sign);
                self.write(v, dst)?;
            }
            GetAddress { src, dst } => {
                let slot = self.slot(var(src)?);
                let v = self.expr(format!("ptrtoint ptr {slot} to {}", ty(self.ctype(dst))));
                self.write(v, dst)?;
            }
            FrameAddress { dst } => {
                let frame = self.expr("call ptr @llvm.frameaddress.p0(i32 0)".into());
                let v = self.expr(format!("ptrtoint ptr {frame} to {}", ty(self.ctype(dst))));
                self.write(v, dst)?;
            }
            Load {
                src_ptr,
                dst,
                volatile,
            } => {
                let p = self.pointer(src_ptr);
                let n = if *volatile {
                    self.expr(format!(
                        "load volatile {}, ptr {p}, align 1",
                        ty(self.ctype(dst))
                    ))
                } else {
                    self.load(&p, self.ctype(dst))
                };
                self.write(n, dst)?;
            }
            Store {
                src,
                dst_ptr,
                volatile,
            } => {
                let p = self.pointer(dst_ptr);
                let n = self.read(src);
                if *volatile {
                    self.line(&format!(
                        "store volatile {} {n}, ptr {p}, align 1",
                        ty(self.ctype(src))
                    ));
                } else {
                    self.store(&n, &p, self.ctype(src));
                }
            }
            CopyToOffset {
                src,
                dst_name,
                offset,
            } => {
                let p = self.offset(dst_name, *offset);
                let n = self.read(src);
                self.store(&n, &p, self.ctype(src));
            }
            CopyFromOffset {
                src_name,
                offset,
                dst,
            } => {
                let p = self.offset(src_name, *offset);
                let n = self.load(&p, self.ctype(dst));
                self.write(n, dst)?;
            }
            AddPtr {
                ptr,
                index,
                scale,
                dst,
            } => {
                let ct = self.ctype(dst);
                let n = self.as_type(ptr, ct);
                let i = self.as_type(index, ct);
                let bytes = self.expr(format!("mul {} {i}, {scale}", ty(ct)));
                let v = self.expr(format!("add {} {n}, {bytes}", ty(ct)));
                self.write(v, dst)?;
            }
            Jump(name) => {
                self.line(&format!("br label %{}", label(name)));
                self.terminated = true;
            }
            JumpIfZero(src, name) | JumpIfNotZero(src, name) => {
                let cond = self.zero_test(src, matches!(inst, JumpIfZero(..)));
                let fall = self.name();
                self.line(&format!(
                    "br i1 {cond}, label %{}, label %{fall}",
                    label(name)
                ));
                writeln!(self.body, "{fall}:").unwrap();
            }
            Label(name) => {
                let label = label(name);
                if !self.terminated {
                    self.line(&format!("br label %{label}"));
                }
                writeln!(self.body, "{label}:").unwrap();
                self.terminated = false;
            }
            JumpIndirect(ptr) => {
                let dest = self.pointer(ptr);
                let labels = self
                    .func
                    .body
                    .iter()
                    .filter_map(|i| {
                        if let LoadLabelAddress(n, _) = i {
                            Some(format!("label %{}", label(n)))
                        } else {
                            None
                        }
                    })
                    .collect::<BTreeSet<_>>();
                let targets = labels.into_iter().collect::<Vec<_>>().join(", ");
                self.line(&format!("indirectbr ptr {dest}, [{targets}]"));
                self.terminated = true;
            }
            LoadLabelAddress(name, dst) => {
                let n = self.expr(format!(
                    "ptrtoint ptr blockaddress({}, %{}) to {}",
                    symbol(&self.func.name),
                    label(name),
                    ty(self.ctype(dst))
                ));
                self.write(n, dst)?;
            }
            Vector(_) => return Err("vector instructions need the native backend".to_string()),
            Unreachable => {
                self.line("unreachable");
                self.terminated = true;
            }
            FunCall { .. } => self.call(inst)?,
            VaStart { dst } => {
                if !self.func.variadic {
                    return Err("va_start in a fixed-argument function".into());
                }
                let ptr = self.slot(var(dst)?);
                self.line(&format!("call void @llvm.va_start.p0(ptr {ptr})"));
            }
            InlineAsm(asm) => self.inline_asm(asm)?,
            AtomicFence => self.line("fence seq_cst"),
            AtomicFetch {
                op,
                ptr,
                arg,
                return_old,
                dst,
            } => {
                let ct = self.ctype(dst);
                let addr = self.pointer(ptr);
                let v = self.as_type(arg, ct);
                let name = match op {
                    Op::Add => "add",
                    Op::Sub => "sub",
                    Op::BitwiseAnd => "and",
                    Op::BitwiseNand => "nand",
                    Op::BitwiseOr => "or",
                    Op::BitwiseXor => "xor",
                    _ => return Err(format!("unsupported atomic operation {op:?}")),
                };
                let old = self.expr(format!(
                    "atomicrmw {name} ptr {addr}, {} {v} seq_cst",
                    ty(ct)
                ));
                let n = if *return_old {
                    old
                } else {
                    self.calculate(op, ct, &old, &v)?
                };
                self.write(n, dst)?;
            }
            AtomicExchange { ptr, value, dst } => {
                let ct = self.ctype(dst);
                let addr = self.pointer(ptr);
                let n = self.as_type(value, ct);
                let old = self.expr(format!("atomicrmw xchg ptr {addr}, {} {n} seq_cst", ty(ct)));
                self.write(old, dst)?;
            }
            AtomicCompareExchange {
                ptr,
                expected,
                desired,
                dst,
            }
            | AtomicCompareSwap {
                ptr,
                expected,
                desired,
                dst,
                ..
            } => {
                let ct = self.ctype(desired);
                let t = ty(ct);
                let addr = self.pointer(ptr);
                let mut location = None;
                let old = if matches!(inst, AtomicCompareExchange { .. }) {
                    let p = self.pointer(expected);
                    let n = self.load(&p, ct);
                    location = Some(p);
                    n
                } else {
                    self.as_type(expected, ct)
                };
                let new = self.read(desired);
                let pair = self.expr(format!(
                    "cmpxchg ptr {addr}, {t} {old}, {t} {new} seq_cst seq_cst"
                ));
                let observed = self.expr(format!("extractvalue {{ {t}, i1 }} {pair}, 0"));
                let success = self.expr(format!("extractvalue {{ {t}, i1 }} {pair}, 1"));
                if let Some(p) = location {
                    let fail = self.name();
                    let join = self.name();
                    self.line(&format!("br i1 {success}, label %{join}, label %{fail}"));
                    writeln!(self.body, "{fail}:").unwrap();
                    self.store(&observed, &p, ct);
                    self.line(&format!("br label %{join}"));
                    writeln!(self.body, "{join}:").unwrap();
                }
                if matches!(
                    inst,
                    AtomicCompareSwap {
                        return_old: true,
                        ..
                    }
                ) {
                    self.write(observed, dst)?;
                } else {
                    self.bool_value(success, dst)?;
                }
            }
            NonlocalJump(_) | BuiltinSetjmp { .. } | BuiltinLongjmp { .. } => {
                return Err("this target does not support nonlocal builtin jumps".into())
            }
        }
        Ok(())
    }
}
