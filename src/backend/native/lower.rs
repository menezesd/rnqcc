//! Lower scalar TACKY into a small set of operations on physical scratch
//! registers. All named objects live in stable stack slots or static storage.
//! Reserve the outgoing argument area once, so no call changes a slot offset.
use super::*;
use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use indexmap::IndexSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Register {
    A,
    B,
    Result,
    Arg(usize),
    Stack,
}

pub(super) enum Op<'a> {
    Line(SourcePosition),
    Label(&'a str),
    Jump(&'a str, Option<(CType, bool)>),
    Constant(Register, i64),
    Address(Register, &'a str, i64),
    StackAddress(Register, i32),
    Read(Register, Register, i32, CType),
    Write(Register, Register, i32, CType),
    Extend(CType, bool),
    Unary(&'a TackyUnaryOp, CType),
    Binary(&'a TackyBinaryOp, CType),
    Call(&'a str, bool),
    CallThrough(i32),
    Return,
    Trap,
}

pub(super) struct Function<'a> {
    program: &'a TackyProgram,
    pub arch: Arch,
    pub frame: i32,
    pub slots: IndexMap<String, i32>,
    pub args: usize,
    pub ops: Vec<Op<'a>>,
    functions: &'a IndexSet<String>,
    indirect: i32,
}

fn align(n: usize, alignment: usize) -> Result<usize, String> {
    n.checked_next_multiple_of(alignment)
        .filter(|v| *v <= i32::MAX as usize)
        .ok_or_else(|| "native ELF frame too large".into())
}

fn scalar(ty: CType) -> Result<CType, String> {
    if ty.is_floating() || ty.size() as usize > pointer_size() || ty == CType::Struct {
        return Err(format!("unsupported native ELF scalar {ty:?}"));
    }
    Ok(ty)
}

fn name(v: &TackyVal) -> Result<&str, String> {
    if let TackyVal::Var(n) = v {
        Ok(n)
    } else {
        Err(format!("expected named object, got {v:?}"))
    }
}

pub(super) fn lower<'a>(
    f: &'a TackyFunction,
    program: &'a TackyProgram,
    functions: &'a IndexSet<String>,
    target: Target,
    regparm: u8,
) -> Result<Function<'a>, String> {
    scalar(f.return_type)?;
    if f.hidden_return
        || !f.struct_param_groups.is_empty()
        || !f.memory_param_blocks.is_empty()
        || !f.hfa_param_groups.is_empty()
        || !f.stack_params.is_empty()
    {
        return Err("native ELF does not yet lower aggregate parameters or returns".into());
    }
    let arch = target.arch;
    let args = match arch {
        Arch::AArch64 | Arch::Riscv64 => 8,
        Arch::X86_64 => 6,
        Arch::Code16 | Arch::I386 => usize::from(regparm.min(3)),
    };
    let word = pointer_size();
    let mut names: IndexSet<String> = f.params.iter().cloned().collect();
    let mut stack_args = 0;
    let mut indirect_call = false;
    for i in &f.body {
        let mut collect = |name: &str| {
            if !names.contains(name) {
                names.insert(name.to_owned());
            }
        };
        for_each_instr_source_var(i, &mut collect);
        for_each_instr_defined_var(i, collect);
        if let TackyInstr::FunCall {
            args: values,
            stack_arg_indices,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups,
            hidden_return,
            indirect,
            variadic,
            ..
        } = i
        {
            if *hidden_return
                || !stack_arg_indices.is_empty()
                || !memory_arg_blocks.is_empty()
                || !struct_arg_groups.is_empty()
                || !hfa_arg_groups.is_empty()
            {
                return Err("unsupported native ELF aggregate call".into());
            }
            let nreg = if *variadic && word == 4 { 0 } else { args };
            stack_args = stack_args.max(values.len().saturating_sub(nreg));
            indirect_call |= *indirect;
        }
    }
    let mut slots = IndexMap::new();
    let indirect = stack_args * word;
    let mut used = indirect + usize::from(indirect_call) * word;
    for name in names {
        if functions.contains(&name)
            || program.global_vars.contains(&name)
            || program.extern_vars.contains(&name)
            || !program.symbol_types.contains_key(&name) && !program.array_sizes.contains_key(&name)
        {
            continue;
        }
        let ty = program
            .symbol_types
            .get(&name)
            .copied()
            .unwrap_or(CType::Int);
        let size = program
            .array_sizes
            .get(&name)
            .copied()
            .unwrap_or(ty.size() as usize);
        let alignment = program
            .symbol_alignments
            .get(&name)
            .copied()
            .unwrap_or_else(|| {
                ty.alignment()
                    .max(if program.array_sizes.contains_key(&name) {
                        word
                    } else {
                        1
                    })
            });
        if alignment == 0 || alignment > 16 || !alignment.is_power_of_two() {
            return Err(format!(
                "unsupported native ELF stack alignment {alignment}"
            ));
        }
        used = align(used, alignment)?;
        slots.insert(name, used as i32);
        used = used
            .checked_add(size.max(1))
            .ok_or("stack frame overflow")?;
    }
    // x86 pushes the return address and a frame pointer. RV64 saves RA
    // and s0 within the frame. AArch64 makes a separate frame record.
    let (extra, remove) = match arch {
        Arch::Code16 | Arch::I386 => (8, 8),
        Arch::Riscv64 => (16, 0),
        _ => (0, 0),
    };
    let frame = align(used.checked_add(extra).ok_or("stack frame overflow")?, 16)? - remove;
    if frame > i32::MAX as usize - 32 - f.params.len() * word {
        return Err("native ELF frame too large".into());
    }
    let mut fun = Function {
        program,
        arch,
        frame: frame as i32,
        slots,
        args,
        ops: vec![],
        functions,
        indirect: indirect as i32,
    };
    use Register::*;
    let incoming = if f.variadic && word == 4 { 0 } else { args };
    for (i, param) in f.params.iter().enumerate() {
        let ct = fun.ct(param)?;
        let reg = if i < incoming {
            Arg(i)
        } else {
            let record = if arch == Arch::Riscv64 { 0 } else { 2 };
            let offset = fun.frame + ((record + i - incoming) * word) as i32;
            fun.ops.push(Op::Read(A, Stack, offset, ct));
            A
        };
        let offset = *fun.slots.get(param).ok_or("missing parameter slot")?;
        fun.ops.push(Op::Write(reg, Stack, offset, ct));
    }
    for inst in &f.body {
        fun.instruction(inst)?;
    }
    Ok(fun)
}

impl<'a> Function<'a> {
    fn ct(&self, n: &str) -> Result<CType, String> {
        scalar(
            self.program
                .symbol_types
                .get(n)
                .copied()
                .unwrap_or(CType::Int),
        )
    }

    fn val_type(&self, v: &TackyVal) -> Result<CType, String> {
        match v {
            TackyVal::Var(n) => self.ct(n),
            TackyVal::Constant(v) if i32::try_from(*v).is_ok() => Ok(CType::Int),
            TackyVal::Constant(_) if pointer_size() == 4 => Ok(CType::UInt),
            TackyVal::Constant(_) => Ok(CType::Long),
            _ => Err(format!("unsupported native ELF literal {v:?}")),
        }
    }

    fn address(&mut self, n: &'a str, r: Register, offset: i64) -> Result<(), String> {
        if let Some(base) = self.slots.get(n) {
            self.ops
                .push(Op::StackAddress(r, displacement(*base, offset)?));
        } else {
            self.ops.push(Op::Address(r, n, offset));
        }
        Ok(())
    }

    fn load(&mut self, v: &'a TackyVal, r: Register) -> Result<CType, String> {
        let ct = self.val_type(v)?;
        match v {
            TackyVal::Constant(n) => self.ops.push(Op::Constant(r, *n)),
            TackyVal::Var(n) if self.functions.contains(n) => {
                self.address(n, r, 0)?;
                return Ok(CType::Pointer);
            }
            TackyVal::Var(n) => self.read(n, 0, r, ct)?,
            _ => unreachable!(),
        }
        Ok(ct)
    }

    fn read(&mut self, n: &'a str, off: i64, r: Register, ty: CType) -> Result<(), String> {
        if let Some(slot) = self.slots.get(n) {
            self.ops
                .push(Op::Read(r, Register::Stack, displacement(*slot, off)?, ty));
        } else {
            self.address(n, r, off)?;
            self.ops.push(Op::Read(r, r, 0, ty));
        }
        Ok(())
    }

    fn write(&mut self, n: &'a str, off: i64, r: Register, ty: CType) -> Result<(), String> {
        if ty != CType::Void {
            if let Some(slot) = self.slots.get(n) {
                self.ops
                    .push(Op::Write(r, Register::Stack, displacement(*slot, off)?, ty));
            } else {
                self.address(n, Register::B, off)?;
                self.ops.push(Op::Write(r, Register::B, 0, ty));
            }
        }
        Ok(())
    }

    fn save(&mut self, v: &'a TackyVal, r: Register) -> Result<(), String> {
        self.write(name(v)?, 0, r, self.val_type(v)?)
    }

    fn instruction(&mut self, inst: &'a TackyInstr) -> Result<(), String> {
        use Register::*;
        use TackyInstr::*;
        match inst {
            SourceLine(pos) => self.ops.push(Op::Line(*pos)),
            Nop => (),
            Unreachable => self.ops.push(Op::Trap),
            Return(v) => {
                self.load(v, Result)?;
                self.ops.push(Op::Return);
            }
            Jump(label) => self.ops.push(Op::Jump(label, None)),
            JumpIfZero(v, label) | JumpIfNotZero(v, label) => {
                let ct = self.load(v, A)?;
                self.ops
                    .push(Op::Jump(label, Some((ct, matches!(inst, JumpIfZero(..))))));
            }
            Label(s) => self.ops.push(Op::Label(s)),
            Unary { src, dst, op } => {
                let ct = self.load(src, A)?;
                self.ops.push(Op::Unary(op, ct));
                self.save(dst, A)?;
            }
            Binary {
                left,
                right,
                op,
                dst,
            } => {
                let ct = self.load(left, A)?;
                let rt = self.load(right, B)?;
                let ty =
                    if matches!(left, TackyVal::Constant(_)) && matches!(right, TackyVal::Var(_)) {
                        rt
                    } else {
                        ct
                    };
                self.ops.push(Op::Binary(op, ty));
                self.save(dst, A)?;
            }
            SignExtend { src, dst }
            | ZeroExtend { src, dst }
            | Copy { src, dst }
            | Truncate { src, dst } => {
                let ty = self.load(src, A)?;
                if matches!(inst, SignExtend { .. } | ZeroExtend { .. }) {
                    self.ops
                        .push(Op::Extend(ty, matches!(inst, SignExtend { .. })));
                }
                self.save(dst, A)?;
            }
            GetAddress { src, dst } => {
                self.address(name(src)?, A, 0)?;
                self.save(dst, A)?;
            }
            AddPtr {
                ptr,
                index,
                scale,
                dst,
            } => {
                let ct = self.load(index, A)?;
                if ct.size() < pointer_size() as i32 {
                    self.ops.push(Op::Extend(ct, ct.is_signed()));
                }
                if *scale != 1 {
                    self.ops.push(Op::Constant(B, *scale));
                    self.ops
                        .push(Op::Binary(&TackyBinaryOp::Mul, CType::Pointer));
                }
                self.load(ptr, B)?;
                self.ops
                    .push(Op::Binary(&TackyBinaryOp::Add, CType::Pointer));
                self.save(dst, A)?;
            }
            Load { src_ptr, dst, .. } => {
                self.load(src_ptr, A)?;
                self.ops.push(Op::Read(A, A, 0, self.val_type(dst)?));
                self.save(dst, A)?;
            }
            Store { src, dst_ptr, .. } => {
                let ct = self.load(src, A)?;
                self.load(dst_ptr, B)?;
                self.ops.push(Op::Write(A, B, 0, ct));
            }
            CopyToOffset {
                src,
                dst_name,
                offset,
            } => {
                let ct = self.load(src, A)?;
                self.write(dst_name, *offset, A, ct)?;
            }
            CopyFromOffset {
                src_name,
                offset,
                dst,
            } => {
                self.read(src_name, *offset, A, self.val_type(dst)?)?;
                self.save(dst, A)?;
            }
            CopyStruct { src_name, dst_name } => {
                let size = self
                    .program
                    .array_sizes
                    .get(src_name)
                    .copied()
                    .ok_or("unknown structure size")?;
                for i in 0..size as i64 {
                    self.read(src_name, i, A, CType::UChar)?;
                    self.write(dst_name, i, A, CType::UChar)?;
                }
            }
            FunCall {
                name,
                args,
                dst,
                indirect,
                variadic,
                ..
            } => {
                let count = if *variadic && pointer_size() == 4 {
                    0
                } else {
                    self.args
                };
                if *indirect {
                    self.read(name, 0, A, CType::Pointer)?;
                    self.ops
                        .push(Op::Write(A, Stack, self.indirect, CType::Pointer));
                }
                // Load stack arguments first, since A can also be an argument
                // register (EAX in the kernel's regparm calling convention).
                for (i, arg) in args.iter().skip(count).enumerate() {
                    self.load(arg, A)?;
                    self.ops.push(Op::Write(
                        A,
                        Stack,
                        (i * pointer_size()) as i32,
                        CType::Pointer,
                    ));
                }
                for (i, arg) in args.iter().take(count).enumerate() {
                    self.load(arg, Arg(i))?;
                }
                if *indirect {
                    self.ops.push(Op::CallThrough(self.indirect));
                } else {
                    self.ops.push(Op::Call(name, *variadic));
                }
                self.save(dst, Result)?;
            }
            _ => return Err(format!("unsupported native ELF instruction {inst:?}")),
        }
        Ok(())
    }
}

fn displacement(base: i32, offset: i64) -> Result<i32, String> {
    offset
        .checked_add(i64::from(base))
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| "native ELF displacement out of range".into())
}
