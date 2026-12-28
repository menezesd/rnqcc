//! Functions are emitted with entry-block allocas. This keeps address-taken
//! objects in memory and lets LLVM promote the remaining slots across joins.
use super::*;

pub(super) struct Function<'m, 'a> {
    pub(super) module: &'m mut Module<'a>,
    pub(super) func: &'a TackyFunction,
    locals: HashMap<String, String>,
    slots: String,
    pub(super) body: String,
    sequence: usize,
    debug: Option<debug::Scope>,
    pub(super) terminated: bool,
    pub(super) result: CType,
}

struct Arguments {
    remaining: u8,
    arch: Arch,
}

impl Arguments {
    fn new(machine: &Machine, variadic: bool) -> Self {
        let arch = machine.target.arch;
        let remaining = if arch.is_ilp32() && !variadic {
            machine.options.regparm
        } else {
            0
        };
        Self { remaining, arch }
    }

    fn aggregate_registers(&mut self, bytes: usize) -> usize {
        let words = bytes.div_ceil(4);
        if words > usize::from(self.remaining) {
            self.remaining = 0;
            0
        } else {
            self.remaining -= words as u8;
            words
        }
    }

    // i386 regparm consumes whole words, never a fraction of a multiword
    // argument. A variadic function always uses the stack for its fixed part.
    fn attr(&mut self, ct: CType) -> String {
        let words = (ct.size() as u8).div_ceil(4);
        let mut flags = String::new();
        if !ct.is_floating() && self.remaining > 0 {
            if words <= self.remaining {
                flags.push_str("inreg ");
            }
            self.remaining = self.remaining.saturating_sub(words);
        }
        flags.push_str(extension(self.arch, ct));
        flags
    }
}

fn extension(arch: Arch, ct: CType) -> &'static str {
    if ct.is_small_integer() {
        if ct.is_signed() {
            "signext "
        } else {
            "zeroext "
        }
    } else if arch == Arch::Riscv64 && matches!(ct, CType::Int | CType::UInt) {
        // Both signed and unsigned XLEN/2 integers are sign extended.
        "signext "
    } else {
        ""
    }
}

fn aggregate_type(bytes: usize) -> CType {
    if bytes <= 8 {
        CType::ULong
    } else {
        CType::UInt128
    }
}

impl<'m, 'a> Function<'m, 'a> {
    pub(super) fn generate(
        module: &'m mut Module<'a>,
        func: &'a TackyFunction,
    ) -> Result<String, String> {
        let machine = module.machine;
        let program = module.program;
        let mut signature = Arguments::new(machine, func.variadic);
        let mut params = Vec::new();
        let result = if func.hidden_return {
            CType::Void
        } else if func.return_type == CType::Struct {
            let bytes = func
                .body
                .iter()
                .find_map(|inst| match inst {
                    TackyInstr::Return(TackyVal::Var(n)) => program.array_sizes.get(n).copied(),
                    _ => None,
                })
                .unwrap_or(8);
            aggregate_type(bytes)
        } else {
            func.return_type
        };
        let debug = module.debug.as_mut().map(|m| m.function(func, program));
        let mut f = Self {
            debug,
            module,
            func,
            locals: HashMap::new(),
            slots: String::new(),
            body: String::new(),
            sequence: 0,
            terminated: false,
            result,
        };
        for (i, name) in func.params.iter().enumerate() {
            let ct = f.ct(name);
            if let Some((_, local, bytes)) = func
                .memory_param_blocks
                .iter()
                .find(|(idx, _, _)| *idx == i)
            {
                let words = signature.aggregate_registers(*bytes);
                if words > 0 {
                    for j in 0..words {
                        params.push(format!("i32 inreg %arg{i}.{j}"));
                        let slot = f.offset(local, (j * 4) as i64);
                        let bits = (bytes - j * 4).min(4) * 8;
                        let word = if bits == 32 {
                            format!("%arg{i}.{j}")
                        } else {
                            f.expr(format!("trunc i32 %arg{i}.{j} to i{bits}"))
                        };
                        f.line(&format!("store i{bits} {word}, ptr {slot}, align 1"));
                    }
                    continue;
                }
                let align = pointer_size();
                params.push(format!("ptr byval([{bytes} x i8]) align {align} %arg{i}"));
                f.locals.insert(local.clone(), format!("%arg{i}"));
                continue;
            }
            let attr = signature.attr(ct);
            let value = if func.hidden_return && i == 0 {
                params.push(format!("ptr {attr}sret(i8) %arg{i}"));
                f.expr(format!("ptrtoint ptr %arg{i} to {}", ty(CType::Pointer)))
            } else {
                params.push(format!("{} {attr}%arg{i}", ty(ct)));
                format!("%arg{i}")
            };
            let slot = f.slot(name);
            f.store(&value, &slot, ct);
        }
        if func.variadic {
            params.push("...".into());
        }
        for inst in &func.body {
            if let TackyInstr::SourceLine(pos) = inst {
                if let (Some(scope), Some(meta)) = (&mut f.debug, &mut f.module.debug) {
                    scope.set_position(meta, *pos);
                }
                continue;
            }
            if f.terminated && !matches!(inst, TackyInstr::Label(_)) {
                continue;
            }
            f.instruction(inst)?;
        }
        if !f.terminated {
            f.line("unreachable");
        }
        let link = f.module.linkage(&func.name, func.global);
        let attr = extension(machine.target.arch, result);
        let free = if machine.options.no_builtin {
            " \"no-builtins\""
        } else {
            ""
        };
        let fp = if machine.options.frame_pointer {
            " \"frame-pointer\"=\"all\""
        } else {
            ""
        };
        let section = f.module.section(&func.name, "");
        let alignment = program
            .symbol_alignments
            .get(&func.name)
            .map(|a| format!(" align {a}"))
            .unwrap_or_default();
        let jump_tables = if machine.options.no_jump_tables {
            " \"no-jump-tables\"=\"true\""
        } else {
            ""
        };
        let debug = f
            .debug
            .as_ref()
            .map(debug::Scope::definition)
            .unwrap_or_default();
        let noinline = if section.is_empty() && !f.module.noinline.contains(func.name.as_str()) {
            ""
        } else {
            " noinline"
        };
        Ok(format!(
            "\ndefine {link}{attr}{} {}({}) nounwind{noinline}{free}{fp}{jump_tables}{section}{alignment}{debug} {{\nentry:\n{}{} }}\n",
            ty(result),
            symbol(&func.name),
            params.join(", "),
            f.slots,
            f.body
        ))
    }

    pub(super) fn call(&mut self, instr: &TackyInstr) -> Result<(), String> {
        let TackyInstr::FunCall {
            name,
            args,
            dst,
            memory_arg_blocks,
            variadic,
            fixed_flat_arg_count,
            hidden_return,
            indirect,
            ..
        } = instr
        else {
            unreachable!()
        };
        let mut signature = Arguments::new(self.module.machine, *variadic);
        let callee = if *indirect {
            self.pointer(&TackyVal::Var(name.clone()))
        } else {
            self.module.reference(name, true)
        };
        let mut arguments = Vec::new();
        let mut types = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let ct = self.ctype(arg);
            let (t, v) = if let Some((_, size, _)) =
                memory_arg_blocks.iter().find(|(idx, _, _)| i == *idx)
            {
                let ptr = self.pointer(arg);
                let words = signature.aggregate_registers(*size);
                if words > 0 {
                    for j in 0..words {
                        let bits = (size - j * 4).min(4) * 8;
                        let addr = self.expr(format!("getelementptr i8, ptr {ptr}, i32 {}", j * 4));
                        let mut word = self.expr(format!("load i{bits}, ptr {addr}, align 1"));
                        if bits != 32 {
                            word = self.expr(format!("zext i{bits} {word} to i32"));
                        }
                        types.push("i32");
                        arguments.push(format!("i32 inreg {word}"));
                    }
                    continue;
                }
                let align = pointer_size();
                ("ptr", format!("byval([{size} x i8]) align {align} {ptr}"))
            } else if *hidden_return && i == 0 {
                (
                    "ptr",
                    format!("{}sret(i8) {}", signature.attr(ct), self.pointer(arg)),
                )
            } else {
                let flags = signature.attr(ct);
                (ty(ct), format!("{flags}{}", self.read(arg)))
            };
            if !*variadic || i < *fixed_flat_arg_count {
                types.push(t);
            }
            arguments.push(format!("{t} {v}"));
        }
        if *variadic {
            types.push("...");
        }
        let mut result = self.ctype(dst);
        if *hidden_return {
            result = CType::Void;
        }
        if result == CType::Struct {
            result = aggregate_type(*self.module.program.array_sizes.get(var(dst)?).unwrap_or(&8));
        }
        let ext = extension(signature.arch, result);
        let call = format!(
            "call {ext}{} ({}) {callee}({})",
            ty(result),
            types.join(", "),
            arguments.join(", ")
        );
        if result == CType::Void {
            self.line(&call);
        } else {
            let value = self.expr(call);
            let slot = self.slot(var(dst)?);
            self.store(&value, &slot, result);
        }
        Ok(())
    }

    pub(super) fn name(&mut self) -> String {
        self.sequence += 1;
        format!("r{}", self.sequence)
    }

    pub(super) fn line(&mut self, inst: &str) {
        if let Some(scope) = &self.debug {
            writeln!(self.body, "  {inst}, !dbg !{}", scope.location()).unwrap();
        } else {
            writeln!(self.body, "  {inst}").unwrap();
        }
    }

    pub(super) fn expr(&mut self, inst: String) -> String {
        let reg = format!("%{}", self.name());
        self.line(&format!("{reg} = {inst}"));
        reg
    }

    fn ct(&self, name: &str) -> CType {
        self.module
            .program
            .symbol_types
            .get(name)
            .copied()
            .unwrap_or(CType::Int)
    }

    pub(super) fn ctype(&self, v: &TackyVal) -> CType {
        match v {
            TackyVal::Var(n) => self.ct(n),
            TackyVal::Constant(c) if i32::try_from(*c).is_ok() => CType::Int,
            TackyVal::Constant(_) => CType::Long,
            TackyVal::Int128Constant(_) => CType::Int128,
            TackyVal::UInt128Constant(_) => CType::UInt128,
            TackyVal::DoubleConstant(_) => CType::Double,
        }
    }

    pub(super) fn slot(&mut self, name: &str) -> String {
        if let Some(slot) = self.locals.get(name) {
            return slot.clone();
        }
        let p = self.module.program;
        if self.module.definitions.contains(name)
            || p.global_vars.contains(name)
            || p.extern_vars.contains(name)
            || (!p.symbol_types.contains_key(name) && !p.array_sizes.contains_key(name))
        {
            return self.module.reference(name, false);
        }
        let ct = self.ct(name);
        let alignment = p
            .symbol_alignments
            .get(name)
            .copied()
            .unwrap_or_else(|| ct.alignment())
            .max(1);
        let size = p
            .array_sizes
            .get(name)
            .copied()
            .unwrap_or_default()
            .max(ct.size() as usize)
            .max(1);
        let slot = format!("%{}", self.name());
        writeln!(
            self.slots,
            "  {slot} = alloca [{size} x i8], align {alignment}"
        )
        .unwrap();
        if !name.starts_with("__rnqcc_") {
            if let (Some(scope), Some(meta)) = (&self.debug, &mut self.module.debug) {
                let param = self.func.params.iter().position(|s| s == name);
                self.slots
                    .push_str(&scope.variable(meta, name, param, p, &slot));
            }
        }
        self.locals.insert(name.into(), slot.clone());
        slot
    }

    pub(super) fn pointer(&mut self, v: &TackyVal) -> String {
        let n = self.as_type(v, CType::Pointer);
        self.expr(format!("inttoptr {} {n} to ptr", ty(CType::Pointer)))
    }

    pub(super) fn offset(&mut self, name: &str, bytes: i64) -> String {
        let p = self.slot(name);
        if bytes == 0 {
            p
        } else {
            self.expr(format!("getelementptr i8, ptr {p}, i64 {bytes}"))
        }
    }

    pub(super) fn read(&mut self, v: &TackyVal) -> String {
        match v {
            TackyVal::Var(n) => {
                let p = self.slot(n);
                self.load(&p, self.ctype(v))
            }
            TackyVal::Constant(c) => c.to_string(),
            TackyVal::Int128Constant(c) => c.to_string(),
            TackyVal::UInt128Constant(c) => c.to_string(),
            TackyVal::DoubleConstant(c) => fp_constant(*c, CType::Double),
        }
    }

    pub(super) fn load(&mut self, p: &str, ct: CType) -> String {
        self.expr(format!("load {}, ptr {p}, align 1", ty(ct)))
    }
    pub(super) fn store(&mut self, v: &str, p: &str, ct: CType) {
        self.line(&format!("store {} {v}, ptr {p}, align 1", ty(ct)));
    }
    pub(super) fn write(&mut self, v: String, dst: &TackyVal) -> Result<(), String> {
        let slot = self.slot(var(dst)?);
        self.store(&v, &slot, self.ctype(dst));
        Ok(())
    }

    pub(super) fn convert(&mut self, v: &TackyVal, to: CType, signed: Option<bool>) -> String {
        let from = self.ctype(v);
        let n = self.read(v);
        if ty(from) == ty(to) {
            return n;
        }
        let extend = from.size() < to.size();
        let op = match (from.is_floating(), to.is_floating()) {
            (true, true) => {
                if extend {
                    "fpext"
                } else {
                    "fptrunc"
                }
            }
            (true, false) => {
                if signed.unwrap_or_else(|| to.is_signed()) {
                    "fptosi"
                } else {
                    "fptoui"
                }
            }
            (false, true) => {
                if signed.unwrap_or_else(|| from.is_signed()) {
                    "sitofp"
                } else {
                    "uitofp"
                }
            }
            (false, false) if !extend => "trunc",
            _ => {
                if signed.unwrap_or_else(|| from.is_signed()) {
                    "sext"
                } else {
                    "zext"
                }
            }
        };
        self.expr(format!("{op} {} {n} to {}", ty(from), ty(to)))
    }
    pub(super) fn as_type(&mut self, v: &TackyVal, to: CType) -> String {
        self.convert(v, to, None)
    }
}

pub(super) fn var(v: &TackyVal) -> Result<&str, String> {
    if let TackyVal::Var(name) = v {
        Ok(name)
    } else {
        Err(format!("expected addressable variable, got {v:?}"))
    }
}
