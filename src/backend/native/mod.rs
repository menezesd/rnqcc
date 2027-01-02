//! Direct little-endian ELF writer. This path needs no assembler, LLVM
//! library or system toolchain. Unsupported instructions are explicit errors.
mod aarch64;
mod args;
mod debug;
mod elf;
mod lower;
mod riscv;
mod x86;

use crate::{lex, parse, resolve, tacky, types::*};
use gimli::{write::CallFrameInstruction as Cfi, Register as DwarfReg};
use indexmap::{IndexMap, IndexSet};
use lower::{Function, Op, Register};
use object::{elf as abi, write::SectionId};
use std::collections::HashMap;

struct Fixup {
    offset: u64,
    kind: u32,
    target: String,
    addend: i64,
}

#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    fixups: Vec<Fixup>,
    body: u64,
    unwind: Vec<(u32, Cfi)>,
    rows: Vec<(u64, SourcePosition)>,
    // RISC-V LO12 refers to the local AUIPC label, not the data symbol.
    anchors: Vec<(String, u64)>,
}

impl Code {
    fn pc(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn word(&mut self, value: u32) {
        self.bytes.extend(value.to_le_bytes());
    }

    fn fix(&mut self, kind: u32, target: &str, addend: i64) {
        self.fixups.push(Fixup {
            offset: self.pc(),
            kind,
            target: target.to_owned(),
            addend,
        });
    }

    fn cfi(&mut self, instruction: Cfi) {
        self.unwind.push((self.pc() as u32, instruction));
    }

    fn line(&mut self, position: SourcePosition) {
        if self.rows.is_empty() {
            self.body = self.pc();
            self.rows.push((0, position));
            return;
        }
        if let Some((offset, pos)) = self.rows.last_mut() {
            if *offset == self.bytes.len() as u64 {
                *pos = position;
                return;
            }
        }
        self.rows.push((self.pc(), position));
    }
}

pub fn compile(source: &str, file: &str, arch: &str, debug_info: bool) -> Result<Vec<u8>, String> {
    let target = match arch {
        "i386-16" => Target::code16_linux(),
        "i386" => Target::i386_linux(),
        "x86_64" => Target::x86_64_linux(),
        "aarch64" => Target::aarch64_linux(),
        "riscv64" => Target::riscv64_linux(),
        _ => {
            return Err(
                "expected --experimental-elf=i386-16, i386, x86_64, aarch64 or riscv64".into(),
            )
        }
    };
    if source.lines().any(|s| s.trim_start().starts_with('#')) {
        return Err("use --native-elf -c with a preprocessor for source directives".into());
    }
    target.with_layout(|| {
        let mut files = IndexSet::new();
        if debug_info {
            files.insert(file.to_owned());
        }
        let (ast, facts) = parse::parse_for_compilation(
            lex::lex_spanned(source)?,
            target,
            parse::ParseOptions::default(),
            debug_info.then_some(&mut files),
        )?;
        let resolved = resolve::resolve(ast).map_err(|e| e.render())?;
        let mut program = tacky::generate_with_options(resolved.program, target, false)?;
        program.symbol_alignments.extend(facts.function_alignments);
        let regparm = if target.arch == Arch::Code16 { 3 } else { 0 };
        emit(
            &program,
            target,
            file,
            &files,
            regparm,
            target.arch == Arch::Riscv64,
            false,
        )
    })
}

pub(crate) fn emit(
    program: &TackyProgram,
    target: Target,
    file: &str,
    files: &IndexSet<String>,
    regparm: u8,
    general_regs_only: bool,
    pic: bool,
) -> Result<Vec<u8>, String> {
    if target.os != TargetOs::Linux {
        return Err("direct ELF requires Linux".into());
    }
    if pic && target.arch == Arch::Code16 {
        return Err("native ELF PIC is unsupported in 16-bit mode".into());
    }
    if pic && !program.thread_local_vars.is_empty() {
        return Err("native ELF PIC does not support local-exec TLS".into());
    }
    if !program.thread_local_vars.is_empty() && !matches!(target.arch, Arch::AArch64 | Arch::X86_64)
    {
        return Err("native ELF local-exec TLS requires AArch64 or x86-64".into());
    }
    if !program.short_vectors.is_empty() {
        return Err("native ELF does not yet support short vectors".into());
    }
    let functions = program
        .top_level
        .iter()
        .filter_map(|item| match item {
            TackyTopLevel::Function(f) => Some(f.name.clone()),
            _ => None,
        })
        .collect();
    let abi = args::Abi {
        arch: target.arch,
        regparm,
        general_regs_only,
        pic,
    };
    let mut elf = elf::Elf::new(target, file, program, general_regs_only);
    let locals = if pic {
        elf.local_definitions(program)
    } else {
        IndexSet::new()
    };
    let mut frames = HashMap::new();
    let mut unwind = Vec::new();
    let mut rows = HashMap::new();
    for item in &program.top_level {
        match item {
            TackyTopLevel::Function(ir) => {
                let f = lower::lower(ir, program, &functions, &locals, abi)
                    .map_err(|e| format!("in function {}: {e}", ir.name))?;
                let code = match target.arch {
                    Arch::Riscv64 => riscv::encode(&f, &ir.name)?,
                    Arch::AArch64 => aarch64::encode(&f)?,
                    _ => x86::encode(&f)?,
                };
                let alignment = program
                    .symbol_alignments
                    .get(&ir.name)
                    .copied()
                    .unwrap_or(1);
                elf.function(ir, &code, alignment)?;
                if !files.is_empty() {
                    let size = code.pc();
                    unwind.push((
                        target.show_symbol(&ir.name),
                        u32::try_from(size).map_err(|_| "function exceeds DWARF size limit")?,
                        code.unwind,
                    ));
                    rows.insert(ir.name.clone(), (code.rows, size));
                    let (register, base) = match target.arch {
                        Arch::X86_64 => (6, -f.frame),
                        Arch::I386 | Arch::Code16 => (5, -f.frame),
                        Arch::AArch64 => (29, -f.frame),
                        Arch::Riscv64 => (8, -f.frame),
                    };
                    let slots = f
                        .slots
                        .into_iter()
                        .map(|(n, off)| (n, i64::from(base + off)))
                        .collect();
                    frames.insert(ir.name.clone(), DebugFrame { register, slots });
                }
            }
            TackyTopLevel::StaticVar(v) if SymbolAttribute::from_marker(&v.name).is_some() => (),
            TackyTopLevel::StaticVar(v) => {
                if v.name.starts_with("__rnqcc_toplevel_asm_") {
                    return Err("native ELF does not accept top-level assembly".into());
                }
                elf.data(&v.name, &v.init_values, v.alignment, v.global, false)?;
            }
            TackyTopLevel::StaticConstant(c) => {
                elf.data(
                    &c.name,
                    std::slice::from_ref(&c.init),
                    c.alignment,
                    false,
                    true,
                )?;
            }
            TackyTopLevel::Alias { .. } => (),
        }
    }
    for item in &program.top_level {
        if let TackyTopLevel::Alias { name, target } = item {
            elf.alias(name, target)?;
        }
    }
    if !files.is_empty() {
        let mut sections = super::dwarf::build(program, &frames, files, target, &rows)?;
        debug::unwind(&mut sections, target.arch, unwind)?;
        debug::emit(&mut elf, sections)?;
    }
    elf.finish()
}
