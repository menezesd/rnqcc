//! Lower scalar TACKY into a small set of operations on physical scratch
//! registers. All named objects live in stable stack slots or static storage.
//! Reserve the outgoing argument area once, so no call changes a slot offset.
use super::args::{Abi, Location};
use super::*;
use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use indexmap::IndexSet;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Register {
    A,
    B,
    Result,
    Arg(usize),
    Stack,
}

impl Register {
    // FP expressions and call results use the first two volatile registers.
    pub fn fp_index(self) -> u8 {
        match self {
            Self::A | Self::Result => 0,
            Self::B => 1,
            Self::Arg(n) => n as u8,
            Self::Stack => unreachable!(),
        }
    }
}

pub(super) enum Op<'a> {
    Line(SourcePosition),
    Label(&'a str),
    Jump(&'a str, Option<(CType, bool)>),
    Constant(Register, i64),
    FloatConstant(Register, f64, CType),
    Convert(CType, CType),
    Address(Register, &'a str, i64),
    GotAddress(Register, &'a str, i32),
    StackAddress(Register, i32),
    Read(Register, Register, i32, CType),
    Write(Register, Register, i32, CType),
    Extend(CType, bool),
    Unary(&'a TackyUnaryOp, CType),
    Binary(&'a TackyBinaryOp, CType),
    Call(&'a str, Option<u8>),
    CallThrough(i32, u8),
    Return,
    Trap,
}

pub(super) struct Function<'a> {
    program: &'a TackyProgram,
    pub abi: Abi,
    return_type: CType,
    pub frame: i32,
    pub slots: IndexMap<String, i32>,
    pub ops: Vec<Op<'a>>,
    functions: &'a IndexSet<String>,
    locals: &'a IndexSet<&'a str>,
    indirect: i32,
    pub va_start: Option<i32>,
}

pub(super) fn align(n: usize, alignment: usize) -> Result<usize, String> {
    n.checked_next_multiple_of(alignment)
        .filter(|v| *v <= i32::MAX as usize)
        .ok_or_else(|| "native ELF frame too large".into())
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
    locals: &'a IndexSet<&'a str>,
    abi: Abi,
) -> Result<Function<'a>, String> {
    if f.return_type != CType::Struct || abi.arch != Arch::AArch64 || f.return_hfa.is_none() {
        abi.scalar(f.return_type)?;
    }
    if f.hidden_return || !f.memory_param_blocks.is_empty() || !f.stack_params.is_empty() {
        return Err("native ELF does not yet lower aggregate parameters or returns".into());
    }
    let arch = abi.arch;
    let mut fun = Function {
        program,
        abi,
        return_type: f.return_type,
        frame: 0,
        slots: IndexMap::new(),
        ops: Vec::new(),
        functions,
        locals,
        indirect: 0,
        va_start: None,
    };
    let word = pointer_size();
    let mut names: IndexSet<String> = f.params.iter().cloned().collect();
    let mut outgoing = 0;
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
            aligned_arg_groups,
            hidden_return,
            indirect,
            variadic,
            fixed_flat_arg_count,
            ..
        } = i
        {
            if *hidden_return
                || !stack_arg_indices.is_empty()
                || !memory_arg_blocks.is_empty()
                || !aligned_arg_groups.is_empty()
            {
                return Err("unsupported native ELF aggregate call".into());
            }
            let mut layout = abi.arguments(*variadic);
            for (index, value) in values.iter().enumerate() {
                layout.check_group(index, struct_arg_groups, hfa_arg_groups)?;
                layout.place(
                    fun.val_type(value)?,
                    !variadic || index < *fixed_flat_arg_count,
                )?;
            }
            outgoing = outgoing.max(layout.bytes);
            indirect_call |= *indirect;
        }
    }
    fun.indirect = outgoing as i32;
    let mut used = outgoing + usize::from(indirect_call) * word;
    // The compiler materializes every intermediate in memory. Limit the
    // frame to simultaneously live temporaries of each size and alignment.
    let spans = crate::backend::common::shareable_temp_intervals(
        f,
        &program.symbol_types,
        &program.array_sizes,
        &program.var_struct_tags,
        &program.global_vars,
    );
    let mut reuse = HashMap::new();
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
        let start = align(used, alignment)?;
        if let Some(&(first, last)) = spans.get(&name) {
            // The earliest finishing slot is reusable only if its final
            // instruction strictly precedes this temporary's definition.
            let slots = reuse
                .entry((size, alignment))
                .or_insert_with(BinaryHeap::new);
            if let Some(&Reverse((end, offset))) = slots.peek() {
                if end < first {
                    slots.pop();
                    slots.push(Reverse((last, offset)));
                    fun.slots.insert(name, offset);
                    continue;
                }
            }
            slots.push(Reverse((last, start as i32)));
        }
        fun.slots.insert(name, start as i32);
        used = start
            .checked_add(size.max(1))
            .ok_or("stack frame overflow")?;
    }
    let varargs = f
        .body
        .iter()
        .any(|i| matches!(i, TackyInstr::VaStart { .. }));
    if varargs && !f.variadic {
        return Err("va_start in a fixed-argument function".into());
    }
    let mut incoming = abi.arguments(f.variadic);
    let va_base = if varargs {
        let base = align(used, 16)?;
        used = base + incoming.va_size();
        Some(base as i32)
    } else {
        None
    };
    // x86 pushes the return address and a frame pointer. RV64 saves RA
    // and s0 within the frame. AArch64 makes a separate frame record.
    let (extra, remove) = match arch {
        // Reserve -4(%ebp) for the caller's GOT register.
        Arch::I386 if abi.pic => (12, 8),
        Arch::Code16 | Arch::I386 => (8, 8),
        Arch::Riscv64 => (16, 0),
        _ => (0, 0),
    };
    let frame = align(used.checked_add(extra).ok_or("stack frame overflow")?, 16)? - remove;
    fun.frame = frame as i32;
    use Register::*;
    let record = if arch == Arch::Riscv64 { 0 } else { 2 * word };
    for (index, param) in f.params.iter().enumerate() {
        incoming.check_group(index, &f.struct_param_groups, &f.hfa_param_groups)?;
        let ct = fun.ct(param)?;
        let slot = *fun.slots.get(param).ok_or("missing parameter slot")?;
        match incoming.place(ct, true)? {
            Location::Reg(i, ty) => fun.ops.push(Op::Write(Arg(i), Stack, slot, ty)),
            Location::Stack(d) => {
                let offset = displacement(fun.frame, i64::from(d) + record as i64)?;
                fun.ops.push(Op::Read(A, Stack, offset, ct));
                fun.ops.push(Op::Write(A, Stack, slot, ct));
            }
            Location::Split => {
                fun.ops.push(Op::Write(Arg(7), Stack, slot, CType::Long));
                fun.ops.push(Op::Read(A, Stack, fun.frame, CType::Long));
                fun.ops.push(Op::Write(A, Stack, slot + 8, CType::Long));
            }
        }
    }
    if let Some(base) = va_base {
        let overflow = displacement(fun.frame, (record + incoming.bytes) as i64)?;
        let base = if arch == Arch::Riscv64 {
            fun.frame - incoming.va_size() as i32
        } else {
            base
        };
        fun.va_start = Some(incoming.save_varargs(&mut fun.ops, base, overflow));
    }
    for inst in &f.body {
        fun.instruction(inst)?;
    }
    Ok(fun)
}

impl<'a> Function<'a> {
    pub fn is_tls(&self, name: &str) -> bool {
        self.program.thread_local_vars.contains(name)
    }

    fn ct(&self, n: &str) -> Result<CType, String> {
        self.abi.scalar(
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
            TackyVal::DoubleConstant(_) => self.abi.scalar(CType::Double),
            _ => Err(format!("unsupported native ELF literal {v:?}")),
        }
    }

    fn address(&mut self, n: &'a str, r: Register, offset: i64) -> Result<(), String> {
        if let Some(base) = self.slots.get(n) {
            self.ops
                .push(Op::StackAddress(r, displacement(*base, offset)?));
        } else if self.abi.pic && !self.locals.contains(n) {
            // GOT slots hold the symbol base. Apply field offsets after loading it.
            self.ops
                .push(Op::GotAddress(r, n, displacement(0, offset)?));
        } else {
            self.ops.push(Op::Address(r, n, offset));
        }
        Ok(())
    }

    fn load(&mut self, v: &'a TackyVal, r: Register) -> Result<CType, String> {
        let ct = self.val_type(v)?;
        self.load_as(v, r, ct)
    }

    // TACKY also represents folded float literals and exactly representable
    // long doubles as binary64. Recover their width from the consuming operation.
    fn load_as(&mut self, v: &'a TackyVal, r: Register, expected: CType) -> Result<CType, String> {
        if let TackyVal::DoubleConstant(value) = v {
            let ct = if expected.is_floating() {
                expected
            } else {
                CType::Double
            };
            self.ops
                .push(Op::FloatConstant(r, *value, self.abi.scalar(ct)?));
            return Ok(ct);
        }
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
            // An FP argument has no corresponding integer argument register.
            // Never overwrite an earlier argument while computing its address.
            let base = if ty.is_floating() { Register::A } else { r };
            self.address(n, base, off)?;
            self.ops.push(Op::Read(r, base, 0, ty));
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

    fn hfa_result(&mut self, v: &'a TackyVal, load: bool) -> Result<(), String> {
        let name = name(v)?;
        let defs = &self.program.struct_defs;
        let fields = self
            .program
            .var_struct_tags
            .get(name)
            .and_then(|tag| defs.get(tag))
            .and_then(|def| def.hfa_fields_with(defs))
            .ok_or("unsupported native ELF aggregate return")?;
        for (i, (offset, ct)) in fields.into_iter().enumerate() {
            let ct = self.abi.scalar(ct)?;
            let offset = i64::try_from(offset).map_err(|_| "HFA offset overflow")?;
            if load {
                self.read(name, offset, Register::Arg(i), ct)?;
            } else {
                self.write(name, offset, Register::Arg(i), ct)?;
            }
        }
        Ok(())
    }

    fn save(&mut self, v: &'a TackyVal, r: Register) -> Result<(), String> {
        if r == Register::Result
            && self.abi.arch == Arch::AArch64
            && self.program.symbol_types.get(name(v)?) == Some(&CType::Struct)
        {
            return self.hfa_result(v, false);
        }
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
                if self.return_type == CType::Struct && matches!(v, TackyVal::Var(_)) {
                    self.hfa_result(v, true)?;
                } else {
                    self.load_as(v, Result, self.return_type)?;
                }
                self.ops.push(Op::Return);
            }
            Jump(label) => self.ops.push(Op::Jump(label, None)),
            JumpIfZero(v, label) | JumpIfNotZero(v, label) => {
                let ct = self.load(v, A)?;
                let zero = matches!(inst, JumpIfZero(..));
                if ct.is_floating() {
                    self.ops.push(Op::Unary(&TackyUnaryOp::LogicalNot, ct));
                    self.ops.push(Op::Jump(label, Some((CType::Int, !zero))));
                } else {
                    self.ops.push(Op::Jump(label, Some((ct, zero))));
                }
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
                let ty = if matches!(left, TackyVal::Constant(_) | TackyVal::DoubleConstant(_))
                    && matches!(right, TackyVal::Var(_))
                {
                    self.val_type(right)?
                } else {
                    self.val_type(left)?
                };
                self.load_as(left, A, ty)?;
                self.load_as(right, B, ty)?;
                self.ops.push(Op::Binary(op, ty));
                self.save(dst, A)?;
            }
            IntToDouble { src, dst }
            | IntToFloat { src, dst }
            | UIntToDouble { src, dst }
            | UIntToFloat { src, dst }
            | DoubleToInt { src, dst }
            | FloatToInt { src, dst }
            | DoubleToUInt { src, dst }
            | FloatToUInt { src, dst }
            | FloatToDouble { src, dst }
            | DoubleToFloat { src, dst }
            | Truncate { src, dst }
            | Copy { src, dst } => {
                let to = self.val_type(dst)?;
                let from = if matches!(inst, Copy { .. }) {
                    self.load_as(src, A, to)?
                } else if matches!(inst, UIntToDouble { .. } | UIntToFloat { .. })
                    && matches!(src, TackyVal::Constant(_))
                {
                    self.load(src, A)?;
                    CType::size_type()
                } else {
                    self.load(src, A)?
                };
                if from != to && (from.is_floating() || to.is_floating()) {
                    self.ops.push(Op::Convert(from, to));
                }
                self.save(dst, A)?;
            }
            SignExtend { src, dst } | ZeroExtend { src, dst } => {
                let ty = self.load(src, A)?;
                self.ops
                    .push(Op::Extend(ty, matches!(inst, SignExtend { .. })));
                self.save(dst, A)?;
            }
            VaStart { dst } => {
                self.ops.push(Op::StackAddress(
                    A,
                    self.va_start.ok_or("missing va_list frame")?,
                ));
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
                name: callee,
                args,
                dst,
                indirect,
                variadic,
                fixed_flat_arg_count,
                ..
            } => {
                let mut layout = self.abi.arguments(*variadic);
                let mut registers = Vec::new();
                if *indirect {
                    self.read(callee, 0, A, CType::Pointer)?;
                    self.ops
                        .push(Op::Write(A, Stack, self.indirect, CType::Pointer));
                }
                // Load stack arguments first, since A can also be an argument
                // register (EAX in the kernel's regparm calling convention).
                for (index, arg) in args.iter().enumerate() {
                    let ct = self.val_type(arg)?;
                    match layout.place(ct, !variadic || index < *fixed_flat_arg_count)? {
                        Location::Reg(i, ty) => registers.push((arg, i, ty)),
                        Location::Split => {
                            self.read(name(arg)?, 8, A, CType::Long)?;
                            self.ops.push(Op::Write(A, Stack, 0, CType::Long));
                            registers.push((arg, 7, CType::Long));
                        }
                        Location::Stack(d) => {
                            self.load(arg, A)?;
                            let slot = if ct.is_floating() { ct } else { CType::Pointer };
                            self.ops.push(Op::Write(A, Stack, d, slot));
                        }
                    }
                }
                for (arg, i, ty) in registers {
                    // RV64 can pass an FP value's raw bits through the integer bank.
                    match arg {
                        TackyVal::Var(n) if self.val_type(arg)? != ty => {
                            self.read(n, 0, Arg(i), ty)?
                        }
                        TackyVal::DoubleConstant(n) if ty == CType::Long => {
                            self.ops.push(Op::Constant(Arg(i), n.to_bits() as i64));
                        }
                        _ => {
                            self.load(arg, Arg(i))?;
                        }
                    }
                }
                if *indirect {
                    self.ops.push(Op::CallThrough(self.indirect, layout.fp));
                } else {
                    self.ops
                        .push(Op::Call(callee, variadic.then_some(layout.fp)));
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
