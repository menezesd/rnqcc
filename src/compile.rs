use crate::backend;
use crate::diagnostic::Diagnostic;
use crate::lex;
use crate::lto;
use crate::optimize;
use crate::parse;
use crate::resolve;
use crate::tacky;
use crate::types::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone, Copy, Default)]
pub struct DumpOptions {
    pub ast: bool,
    pub tacky_pre_opt: bool,
    pub tacky: bool,
    pub asm_ir: bool,
    pub source_comments: bool,
    pub debug_info: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct WarningOptions {
    pub enabled: bool,
    pub unreachable: bool,
    pub missing_return: bool,
    pub uninitialized: bool,
    pub compare_distinct_pointer_types: bool,
    pub deprecated_declarations: bool,
    pub error: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CompatibilityOptions {
    pub native_elf: bool,
    pub visibility: ElfVisibility,
    pub function_sections: bool,
    pub data_sections: bool,
    pub permissive: bool,
    pub gnu_inline_mode: bool,
    pub no_builtin: bool,
    pub freestanding: bool,
    pub general_regs_only: bool,
    pub kernel_code_model: bool,
    pub short_wchar: bool,
    pub unsigned_char: Option<bool>,
    pub regparm: u8,
    pub pic: bool,
    pub no_jump_tables: bool,
    pub no_unwind_tables: bool,
    pub vectorizer: optimize::vectorize::Options,
    pub no_sibling_calls: bool,
    pub frame_pointer: bool,
    /// 256-bit x86 vector registers may be used.
    pub avx: bool,
    pub no_vector_registers: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct CompileOptions<'a> {
    pub target: &'a Target,
    pub opt_flags: &'a optimize::OptimizationFlags,
    pub no_coalescing: bool,
    pub instrument_functions: bool,
    pub compatibility: CompatibilityOptions,
    pub dumps: DumpOptions,
    pub warnings: WarningOptions,
}

impl Default for WarningOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            unreachable: true,
            missing_return: true,
            uninitialized: false,
            compare_distinct_pointer_types: true,
            deprecated_declarations: true,
            error: false,
        }
    }
}

impl WarningOptions {
    fn allows(self, warning: &crate::diagnostic::Warning) -> bool {
        if !self.enabled {
            return false;
        }
        match warning.kind {
            crate::diagnostic::WarningKind::UnreachableStatement { .. } => self.unreachable,
            crate::diagnostic::WarningKind::MissingReturn { .. } => self.missing_return,
            crate::diagnostic::WarningKind::Uninitialized { .. } => self.uninitialized,
            crate::diagnostic::WarningKind::NegativeShiftCount => true,
            crate::diagnostic::WarningKind::CompareDistinctPointerTypes => {
                self.compare_distinct_pointer_types
            }
            crate::diagnostic::WarningKind::DeprecatedDeclaration { .. } => {
                self.deprecated_declarations
            }
        }
    }
}

fn val_is_assignable(val: &TackyVal) -> bool {
    matches!(val, TackyVal::Var(_))
}

pub fn validate_tacky_program(program: &TackyProgram) -> Result<(), String> {
    let mut all_labels = HashSet::new();
    for item in &program.top_level {
        let TackyTopLevel::Function(function) = item else {
            continue;
        };
        for instr in &function.body {
            if let TackyInstr::Label(label) = instr {
                if !all_labels.insert(label.as_str()) {
                    return Err(format!(
                        "function '{}' has duplicate TACKY label '{}'",
                        function.name, label
                    ));
                }
            }
        }
    }

    for item in &program.top_level {
        let TackyTopLevel::Function(function) = item else {
            continue;
        };
        let mut labels = HashSet::new();
        for instr in &function.body {
            if let TackyInstr::Label(label) = instr {
                if !labels.insert(label.as_str()) {
                    return Err(format!(
                        "function '{}' has duplicate TACKY label '{}'",
                        function.name, label
                    ));
                }
            }
        }

        for instr in &function.body {
            match instr {
                TackyInstr::NonlocalJump(label) | TackyInstr::LoadLabelAddress(label, _)
                    if !all_labels.contains(label.as_str()) =>
                {
                    return Err(format!(
                        "function '{}' references undefined TACKY label '{}'",
                        function.name, label
                    ));
                }
                _ => {}
            }

            match instr {
                TackyInstr::Unary { dst, .. }
                | TackyInstr::Binary { dst, .. }
                | TackyInstr::Copy { dst, .. }
                | TackyInstr::SignExtend { dst, .. }
                | TackyInstr::ZeroExtend { dst, .. }
                | TackyInstr::Truncate { dst, .. }
                | TackyInstr::IntToDouble { dst, .. }
                | TackyInstr::IntToFloat { dst, .. }
                | TackyInstr::DoubleToInt { dst, .. }
                | TackyInstr::FloatToInt { dst, .. }
                | TackyInstr::UIntToDouble { dst, .. }
                | TackyInstr::UIntToFloat { dst, .. }
                | TackyInstr::DoubleToUInt { dst, .. }
                | TackyInstr::FloatToUInt { dst, .. }
                | TackyInstr::FloatToDouble { dst, .. }
                | TackyInstr::DoubleToFloat { dst, .. }
                | TackyInstr::FrameAddress { dst }
                | TackyInstr::LoadLabelAddress(_, dst)
                | TackyInstr::VaStart { dst }
                | TackyInstr::AtomicFetch { dst, .. }
                | TackyInstr::AtomicExchange { dst, .. }
                | TackyInstr::AtomicCompareExchange { dst, .. }
                | TackyInstr::AtomicCompareSwap { dst, .. }
                | TackyInstr::GetAddress { dst, .. }
                | TackyInstr::Load { dst, .. }
                | TackyInstr::CopyFromOffset { dst, .. }
                | TackyInstr::AddPtr { dst, .. } => {
                    if !val_is_assignable(dst) {
                        return Err(format!(
                            "function '{}' has non-assignable TACKY destination in {:?}",
                            function.name, instr
                        ));
                    }
                    if let TackyInstr::CopyFromOffset { offset, .. } = instr {
                        if *offset < 0 {
                            return Err(format!(
                                "function '{}' has negative aggregate offset in {:?}",
                                function.name, instr
                            ));
                        }
                    }
                    if let TackyInstr::AddPtr { scale, .. } = instr {
                        if *scale < 0 {
                            return Err(format!(
                                "function '{}' has negative pointer scale {}",
                                function.name, scale
                            ));
                        }
                    }
                }
                TackyInstr::Jump(label)
                | TackyInstr::JumpIfZero(_, label)
                | TackyInstr::JumpIfNotZero(_, label)
                    if !labels.contains(label.as_str()) =>
                {
                    return Err(format!(
                        "function '{}' jumps to undefined TACKY label '{}'",
                        function.name, label
                    ));
                }
                TackyInstr::FunCall {
                    args,
                    dst,
                    stack_arg_indices,
                    memory_arg_blocks,
                    struct_arg_groups,
                    fixed_flat_arg_count,
                    ..
                } => {
                    if !val_is_assignable(dst) {
                        return Err(format!(
                            "function '{}' has non-assignable call destination",
                            function.name
                        ));
                    }
                    if *fixed_flat_arg_count > args.len() {
                        return Err(format!(
                            "function '{}' call fixed arg count {} exceeds flattened arg count {}",
                            function.name,
                            fixed_flat_arg_count,
                            args.len()
                        ));
                    }
                    if let Some(index) =
                        stack_arg_indices.iter().find(|index| **index >= args.len())
                    {
                        return Err(format!(
                            "function '{}' call stack arg index {} exceeds flattened arg count {}",
                            function.name,
                            index,
                            args.len()
                        ));
                    }
                    for (start, count, classes) in struct_arg_groups {
                        let range_exceeds_args =
                            *start > args.len() || *count > args.len().saturating_sub(*start);
                        if range_exceeds_args || classes.len() != *count {
                            return Err(format!(
                                "function '{}' has invalid struct argument group {:?}",
                                function.name,
                                (start, count, classes)
                            ));
                        }
                    }
                    for (index, size, align) in memory_arg_blocks {
                        if *index >= args.len() || *align == 0 {
                            return Err(format!(
                                "function '{}' has invalid memory argument block {:?}",
                                function.name,
                                (index, size, align)
                            ));
                        }
                    }
                }
                TackyInstr::CopyToOffset { offset, .. } if *offset < 0 => {
                    return Err(format!(
                        "function '{}' has negative aggregate offset in {:?}",
                        function.name, instr
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn asm_operand_has_pseudo(operand: &AsmOperand) -> bool {
    matches!(operand, AsmOperand::Pseudo(_) | AsmOperand::PseudoMem(_, _))
}

fn asm_operands_have_pseudo(operands: &[&AsmOperand]) -> bool {
    operands.iter().copied().any(asm_operand_has_pseudo)
}

fn asm_instr_has_pseudo(instr: &AsmInstr) -> bool {
    match instr {
        // Inline asm operands are always assigned hard registers.
        AsmInstr::InlineAsm(_) => false,
        AsmInstr::Vector(vector) => {
            let operands = vector.args.iter().chain([&vector.dst]);
            operands
                .into_iter()
                .any(|(_, op)| asm_operand_has_pseudo(op))
        }
        AsmInstr::Mov(_, src, dst)
        | AsmInstr::Movsx(_, _, src, dst)
        | AsmInstr::MovZeroExtend(_, _, src, dst)
        | AsmInstr::Binary(_, _, src, dst)
        | AsmInstr::Cmp(_, src, dst)
        | AsmInstr::Lea(src, dst)
        | AsmInstr::And(_, src, dst)
        | AsmInstr::Or(_, src, dst)
        | AsmInstr::Xor(_, src, dst)
        | AsmInstr::Test(_, src, dst)
        | AsmInstr::Shl(_, src, dst)
        | AsmInstr::Shr(_, src, dst)
        | AsmInstr::Sar(_, src, dst)
        | AsmInstr::Ror(_, src, dst)
        | AsmInstr::Rol(_, src, dst)
        | AsmInstr::Cvtss2sd(src, dst)
        | AsmInstr::Cvtsd2ss(src, dst)
        | AsmInstr::AArch64FloatToDouble(src, dst)
        | AsmInstr::AArch64DoubleToFloat(src, dst) => asm_operands_have_pseudo(&[src, dst]),
        AsmInstr::Unary(_, _, operand)
        | AsmInstr::Idiv(_, operand)
        | AsmInstr::Div(_, operand)
        | AsmInstr::SetCC(_, operand)
        | AsmInstr::Push(operand)
        | AsmInstr::JmpIndirect(operand)
        | AsmInstr::LoadLabelAddress(_, operand)
        | AsmInstr::Fld(_, operand)
        | AsmInstr::Fstp(_, operand)
        | AsmInstr::Fisttp(_, operand)
        | AsmInstr::FldQ(operand)
        | AsmInstr::X87Push(_, operand)
        | AsmInstr::X87Pop(_, operand)
        | AsmInstr::X87Load(_, operand)
        | AsmInstr::X87Store(operand)
        | AsmInstr::X87StoreFloat(_, operand)
        | AsmInstr::X87StoreInt(_, operand) => asm_operand_has_pseudo(operand),
        AsmInstr::Cvtsi2sd(_, _, dst)
        | AsmInstr::Cvtsi2ss(_, _, dst)
        | AsmInstr::Cvttsd2si(_, _, dst)
        | AsmInstr::Cvttss2si(_, _, dst) => asm_operand_has_pseudo(dst),
        AsmInstr::MulFull(_, operand)
        | AsmInstr::LoadIndirect(_, _, operand)
        | AsmInstr::StoreIndirect(_, operand, _)
        | AsmInstr::AArch64LoadAdjusted(_, operand, _, _)
        | AsmInstr::AArch64StoreOutgoingArg(_, operand, _, _)
        | AsmInstr::AtomicRmw(_, _, _, operand)
        | AsmInstr::AtomicExchange(_, operand)
        | AsmInstr::AtomicCompareExchange(_, operand)
        | AsmInstr::AtomicCompareSwap(_, _, operand) => asm_operand_has_pseudo(operand),
        AsmInstr::X87LoadIndirect(_, _) | AsmInstr::X87StoreIndirect(_) => false,
        AsmInstr::AArch64Umulh(left, right, dst) => asm_operands_have_pseudo(&[left, right, dst]),
        AsmInstr::AArch64AddPtr(ptr, index, _, dst)
        | AsmInstr::AArch64Rem(_, _, ptr, index, dst) => {
            asm_operands_have_pseudo(&[ptr, index, dst])
        }
        AsmInstr::AArch64Extr(left, right, _, dst) => asm_operands_have_pseudo(&[left, right, dst]),
        AsmInstr::AArch64UIntToDouble(_, src, dst)
        | AsmInstr::AArch64UIntToFloat(_, src, dst)
        | AsmInstr::AArch64DoubleToUInt(_, src, dst)
        | AsmInstr::AArch64FloatToUInt(_, src, dst) => asm_operands_have_pseudo(&[src, dst]),
        AsmInstr::BuiltinSetjmp { buf, dst, .. } => asm_operands_have_pseudo(&[buf, dst]),
        AsmInstr::BuiltinLongjmp { buf, value } => asm_operands_have_pseudo(&[buf, value]),
        AsmInstr::CopyToStackArg { src_ptr, .. } => asm_operand_has_pseudo(src_ptr),
        AsmInstr::CopyFromStackArg { dst, .. } => asm_operand_has_pseudo(dst),
        AsmInstr::X87Binary(_)
        | AsmInstr::Fxch
        | AsmInstr::FstpQ
        | AsmInstr::Jmp(_)
        | AsmInstr::NonlocalJmp(_)
        | AsmInstr::JmpCC(_, _)
        | AsmInstr::SourceLine(_)
        | AsmInstr::Label(_)
        | AsmInstr::Call(_, _, _, _, _)
        | AsmInstr::Pop(_)
        | AsmInstr::Cdq(_)
        | AsmInstr::Unreachable
        | AsmInstr::Ret
        | AsmInstr::TailCall(..)
        | AsmInstr::AllocateStack(_)
        | AsmInstr::DeallocateStack(_)
        | AsmInstr::AArch64SaveLink { .. }
        | AsmInstr::AArch64RestoreLink(_)
        | AsmInstr::AArch64AllocateLargeStack(_)
        | AsmInstr::AArch64DeallocateLargeStack(_)
        | AsmInstr::AArch64StoreLargeLocalBase { .. }
        | AsmInstr::X86SetVarargsXmmCount(_)
        | AsmInstr::AtomicFence
        | AsmInstr::X87Compare
        | AsmInstr::X87UnaryNeg => false,
    }
}

pub fn validate_asm_program(program: &AsmProgram) -> Result<(), String> {
    let mut all_labels = HashSet::new();
    for item in &program.top_level {
        let AsmTopLevel::Function(function) = item else {
            continue;
        };
        for instr in &function.instructions {
            if let AsmInstr::Label(label) = instr {
                if !all_labels.insert(label.as_str()) {
                    return Err(format!(
                        "function '{}' has duplicate assembly label '{}'",
                        function.name, label
                    ));
                }
            }
        }
    }

    for item in &program.top_level {
        let AsmTopLevel::Function(function) = item else {
            continue;
        };
        let mut labels = HashSet::new();
        for instr in &function.instructions {
            if let AsmInstr::Label(label) = instr {
                if !labels.insert(label.as_str()) {
                    return Err(format!(
                        "function '{}' has duplicate assembly label '{}'",
                        function.name, label
                    ));
                }
            }
        }
        for instr in &function.instructions {
            match instr {
                AsmInstr::Jmp(label) | AsmInstr::JmpCC(_, label)
                    if !labels.contains(label.as_str()) =>
                {
                    return Err(format!(
                        "function '{}' jumps to undefined assembly label '{}'",
                        function.name, label
                    ));
                }
                AsmInstr::LoadLabelAddress(label, _) if !all_labels.contains(label.as_str()) => {
                    return Err(format!(
                        "function '{}' references undefined assembly label '{}'",
                        function.name, label
                    ));
                }
                _ if asm_instr_has_pseudo(instr) => {
                    return Err(format!(
                        "function '{}' has unresolved pseudo operand in {:?}",
                        function.name, instr
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// A command-line default applies to definitions with external linkage.
/// An explicit attribute on an earlier declaration wins, including "default".
fn apply_elf_visibility(program: &mut TackyProgram, visibility: ElfVisibility) {
    let mut explicit = HashSet::new();
    for item in &program.top_level {
        if let TackyTopLevel::StaticVar(v) = item {
            if let Some((SymbolAttribute::Visibility(_), name)) =
                SymbolAttribute::from_marker(&v.name)
            {
                explicit.insert(name);
            }
        }
    }
    let mut markers = Vec::new();
    for item in &program.top_level {
        let name = match item {
            TackyTopLevel::Function(f) if f.global => &f.name,
            TackyTopLevel::StaticVar(v)
                if v.global && SymbolAttribute::from_marker(&v.name).is_none() =>
            {
                &v.name
            }
            TackyTopLevel::Alias { name, .. } => name,
            _ => continue,
        };
        if !explicit.contains(name.as_str()) {
            markers.push(TackyTopLevel::StaticVar(TackyStaticVar {
                name: SymbolAttribute::Visibility(visibility).marker_name(name),
                global: false,
                thread_local: false,
                alignment: 1,
                init_values: vec![],
                tentative: false,
            }));
        }
    }
    program.top_level.extend(markers);
}

/// Split definitions after private helpers have inherited any explicit
/// section. Linker scripts can rely on those names, e.g. .init.text.
fn place_elf_sections(
    p: &mut TackyProgram,
    target: Target,
    opts: CompatibilityOptions,
    readonly: &HashSet<String>,
) {
    let placed: HashSet<&str> = p
        .top_level
        .iter()
        .filter_map(|item| {
            if let TackyTopLevel::StaticVar(v) = item {
                if let Some((SymbolAttribute::Section(_), n)) =
                    SymbolAttribute::from_marker(&v.name)
                {
                    return Some(n);
                }
            }
            None
        })
        .collect();
    let mut extra = vec![];
    for item in &p.top_level {
        let (name, prefix) = match item {
            TackyTopLevel::Function(f) if opts.function_sections => (&f.name, ".text"),
            TackyTopLevel::StaticVar(v)
                if (opts.data_sections || readonly.contains(&v.name))
                    && !v.thread_local
                    && SymbolAttribute::from_marker(&v.name).is_none()
                    && !v.name.starts_with("__rnqcc_toplevel_asm_")
                    && backend::common::init_function_section(&v.name, &target).is_none() =>
            {
                let zero = v
                    .init_values
                    .iter()
                    .all(|i| matches!(i, StaticInit::ZeroInit(_)));
                let prefix = if readonly.contains(&v.name) {
                    let relocated = v.init_values.iter().any(|i| {
                        matches!(
                            i,
                            StaticInit::PointerInit(_) | StaticInit::PointerInitOffset(..)
                        )
                    });
                    if relocated && (opts.pic || !opts.freestanding) {
                        ".data.rel.ro"
                    } else {
                        ".rodata"
                    }
                } else if zero {
                    ".bss"
                } else {
                    ".data"
                };
                (&v.name, prefix)
            }
            _ => continue,
        };
        if !placed.contains(name.as_str()) {
            let section = if prefix == ".text" || opts.data_sections {
                format!("{prefix}.{}", target.show_symbol(name))
            } else {
                prefix.to_owned()
            };
            extra.push(TackyTopLevel::StaticVar(TackyStaticVar {
                name: SymbolAttribute::Section(section).marker_name(name),
                global: false,
                thread_local: false,
                alignment: 1,
                init_values: vec![],
                tentative: false,
            }));
        }
    }
    p.top_level.extend(extra);
}

pub fn compile(stage: &Stage, src_file: &str, options: CompileOptions<'_>) -> Result<(), String> {
    compile_to(stage, src_file, options, None)
}

/// An optional private output path receives the ELF bytes directly, bypassing
/// the assembly-file handoff used by the system assembler.
pub fn compile_to(
    stage: &Stage,
    src_file: &str,
    options: CompileOptions<'_>,
    object: Option<&str>,
) -> Result<(), String> {
    compile_source(stage, src_file, src_file, options, object, None)
}

/// Keep the original translation unit name when compiling a temporary .i.
pub fn compile_source(
    stage: &Stage,
    src_file: &str,
    origin: &str,
    options: CompileOptions<'_>,
    object: Option<&str>,
    assembler_arch: Option<&str>,
) -> Result<(), String> {
    compile_sources(
        stage,
        &[(src_file.to_string(), origin.to_string())],
        false,
        options,
        object,
        assembler_arch,
    )
}

/// Compiles several preprocessed files, given with their original names, as
/// one. The output is named after the first. `whole_program` says that no
/// other object refers to what they define.
pub fn compile_sources(
    stage: &Stage,
    sources: &[(String, String)],
    whole_program: bool,
    options: CompileOptions<'_>,
    object: Option<&str>,
    assembler_arch: Option<&str>,
) -> Result<(), String> {
    options
        .target
        .with_char_layout(options.compatibility.unsigned_char, || {
            if options.compatibility.avx && options.target.arch == Arch::X86_64 {
                let current = crate::target::max_vector_alignment();
                crate::target::set_max_vector_alignment(current.max(32));
            }
            let [(src_file, origin), ..] = sources else {
                return Err("no input files".to_string());
            };
            let unit = if sources.len() == 1 && !whole_program {
                front_end(stage, src_file, origin, options, 0)?
            } else {
                let mut units = Vec::with_capacity(sources.len());
                for (index, (src_file, origin)) in sources.iter().enumerate() {
                    let first_id = index
                        .checked_mul(lto::UNIT_IDS)
                        .ok_or("too many input files")?;
                    let Some(unit) = front_end(stage, src_file, origin, options, first_id)? else {
                        return Err("cannot stop before the files are joined".to_string());
                    };
                    units.push((unit, crate::target::take_asm_labels()));
                }
                let (unit, labels) = lto::merge(units, whole_program)?;
                for (name, label) in labels {
                    crate::target::set_asm_label(name, label);
                }
                Some(unit)
            };
            match unit {
                Some(unit) => back_end(
                    stage,
                    object,
                    src_file,
                    origin,
                    unit,
                    options,
                    assembler_arch,
                ),
                None => Ok(()),
            }
        })
}

fn vectorizes(options: &CompileOptions<'_>) -> bool {
    let compatibility = &options.compatibility;
    options.opt_flags.vectorize
        && !compatibility.kernel_code_model
        && !compatibility.general_regs_only
        && !compatibility.freestanding
        && !compatibility.native_elf
}

/// Lowers a source file to TACKY. Returns nothing if `stage` ends earlier.
fn front_end(
    stage: &Stage,
    src_file: &str,
    origin: &str,
    options: CompileOptions<'_>,
    first_id: usize,
) -> Result<Option<lto::Unit>, String> {
    let target = options.target;
    let opt_flags = options.opt_flags;
    let instrument_functions = options.instrument_functions;
    let compatibility = options.compatibility;
    let dumps = options.dumps;
    let warnings = options.warnings;

    let source_bytes =
        std::fs::read(src_file).map_err(|err| format!("could not read {}: {}", src_file, err))?;
    let source = decode_c_source_bytes(&source_bytes);
    let mapped_source = strip_preprocessor_line_markers_with_map(&source);

    // Lex
    let mut spanned_tokens =
        lex::lex_spanned_with_line_map(&mapped_source.source, mapped_source.line_map.clone())
            .map_err(|err| {
                render_lex_error(&mapped_source.source, &mapped_source.line_map, &err)
            })?;
    // With short wchar_t, L literals use the same code units and type as
    // u literals. Normalize before parsing so this also covers .i inputs.
    if compatibility.short_wchar {
        for spanned in &mut spanned_tokens {
            match &mut spanned.token {
                Token::WideStringLiteral(s) => {
                    spanned.token = Token::Utf16StringLiteral(std::mem::take(s))
                }
                Token::WideCharLiteral(c) => spanned.token = Token::Utf16CharLiteral(*c),
                _ => {}
            }
        }
    }
    let tokens: Vec<_> = spanned_tokens
        .iter()
        .map(|spanned| spanned.token.clone())
        .collect();
    if *stage == Stage::Lex {
        println!("{:#?}", tokens);
        return Ok(None);
    }

    // Parse
    let mut debug_files = indexmap::IndexSet::new();
    let check_init = warnings.enabled && warnings.uninitialized;
    let source_locations = dumps.debug_info || check_init;
    if source_locations {
        // A translation unit may start with several nonempty headers.
        // Keep the command-line input as the compilation unit's name.
        debug_files.insert(origin.to_string());
    }
    let optimize_source = opt_flags.fold_constants && !instrument_functions;
    let (ast, mut facts) = parse::parse_for_compilation(
        spanned_tokens.clone(),
        *target,
        parse::ParseOptions {
            gnu_inline_mode: compatibility.gnu_inline_mode,
            no_builtin: compatibility.no_builtin || compatibility.freestanding,
            optimize: optimize_source,
        },
        source_locations.then_some(&mut debug_files),
    )?;
    if *stage == Stage::Parse {
        println!("{:#?}", ast);
        return Ok(None);
    }
    if dumps.ast {
        eprintln!("{:#?}", ast);
    }

    // Validate (resolve variables, label loops)
    let resolved =
        resolve::resolve_from(ast, first_id).map_err(|diagnostic| diagnostic.render())?;
    let active_warnings: Vec<_> = resolved
        .warnings
        .iter()
        .filter(|warning| warnings.allows(warning))
        .collect();
    for warning in &active_warnings {
        eprintln!("rnqcc: {}", warning.render());
    }
    if warnings.error && !active_warnings.is_empty() {
        return Err("warnings treated as errors".to_string());
    }
    let mut resolved_ast = resolved.program;
    if *stage == Stage::Validate && !check_init {
        println!("{:#?}", resolved_ast);
        return Ok(None);
    }
    let validation_dump = (*stage == Stage::Validate).then(|| format!("{resolved_ast:#?}"));

    if optimize_source {
        optimize::source::simplify(&mut resolved_ast, &facts, !compatibility.no_builtin);
    }

    // Generate TACKY IR
    let mut tacky_output = tacky::generator::generate_for_codegen(
        resolved_ast,
        *target,
        instrument_functions,
        compatibility.permissive,
        tacky::generator::LoweringOptions {
            arithmetic: vectorizes(&options),
            registers: matches!(target.arch, Arch::AArch64 | Arch::X86_64)
                && !compatibility.general_regs_only
                && !compatibility.no_vector_registers
                && !compatibility.native_elf,
            wide: compatibility.avx,
            kernel_code_model: compatibility.kernel_code_model,
            defer_intrinsics: opt_flags.fold_constants && !compatibility.native_elf,
        },
        first_id,
    )
    .map_err(|err| Diagnostic::tacky(err).render())?;
    tacky_output
        .program
        .symbol_alignments
        .extend(std::mem::take(&mut facts.function_alignments));
    if check_init {
        tacky_output
            .warnings
            .extend(crate::cfg::uninitialized::warnings(
                &mut tacky_output.program,
                &debug_files,
            ));
        if !dumps.debug_info {
            for item in &mut tacky_output.program.top_level {
                if let TackyTopLevel::Function(f) = item {
                    f.body.retain(|i| !matches!(i, TackyInstr::SourceLine(_)));
                }
            }
            debug_files.clear();
        }
    }
    let active_warnings: Vec<_> = tacky_output
        .warnings
        .iter()
        .filter(|warning| warnings.allows(warning))
        .collect();
    for warning in &active_warnings {
        eprintln!("rnqcc: {}", warning.render());
    }
    if warnings.error && !active_warnings.is_empty() {
        return Err("warnings treated as errors".to_string());
    }
    if let Some(dump) = validation_dump {
        println!("{dump}");
        return Ok(None);
    }
    let tacky_program = tacky_output.program;
    validate_tacky_program(&tacky_program).map_err(|err| Diagnostic::tacky(err).render())?;
    if dumps.tacky_pre_opt {
        eprintln!("{:#?}", tacky_program);
    }
    if *stage == Stage::Tacky {
        println!("{:#?}", tacky_program);
        return Ok(None);
    }

    Ok(Some(lto::Unit {
        program: tacky_program,
        inline: tacky_output.inline,
        facts,
        debug_files,
    }))
}

fn back_end(
    stage: &Stage,
    object: Option<&str>,
    src_file: &str,
    origin: &str,
    unit: lto::Unit,
    options: CompileOptions<'_>,
    assembler_arch: Option<&str>,
) -> Result<(), String> {
    let target = options.target;
    let opt_flags = options.opt_flags;
    let no_coalescing = options.no_coalescing;
    let compatibility = options.compatibility;
    let dumps = options.dumps;
    let optimize_source = opt_flags.fold_constants && !options.instrument_functions;
    let vectorize = vectorizes(&options);
    let lto::Unit {
        program: mut tacky_program,
        mut inline,
        facts,
        debug_files,
    } = unit;

    // Optimize TACKY IR
    if opt_flags.interprocedural_constant_propagation {
        inline.specialize_switches(&mut tacky_program);
        if opt_flags.eliminate_unreachable_code {
            // Discard generic wrappers before collecting direct-call facts.
            inline.prune_internal(&mut tacky_program, compatibility.freestanding);
        }
    }
    optimize::optimize_with_linkage(
        &mut tacky_program,
        opt_flags,
        compatibility.freestanding,
        !compatibility.freestanding
            && !compatibility.kernel_code_model
            && !(compatibility.pic
                && target.os == TargetOs::Linux
                && compatibility.visibility == ElfVisibility::Default),
        &inline.owners,
        Some(&facts.constant_arrays),
    );
    let pruned_calls = !(opt_flags.fold_constants && opt_flags.eliminate_unreachable_code)
        && optimize::discard_dead_calls(&mut tacky_program);
    if pruned_calls || opt_flags.eliminate_unreachable_code || opt_flags.inline_functions {
        inline.prune(&mut tacky_program);
    }
    backend::bit_count::lower(&mut tacky_program, target.arch);
    if vectorize && !dumps.debug_info {
        optimize::vectorize::run(
            &mut tacky_program,
            target.arch,
            optimize_source.then_some(&facts.volatile_functions),
            compatibility.vectorizer,
        );
    }
    if opt_flags.licm && !compatibility.freestanding && !dumps.debug_info {
        optimize::control::rotate_loops(&mut tacky_program);
    }
    if target.arch == Arch::X86_64 && target.os == TargetOs::MacOs {
        backend::thread_local::lower(&mut tacky_program);
    }
    validate_tacky_program(&tacky_program).map_err(|err| Diagnostic::tacky(err).render())?;
    if dumps.tacky {
        eprintln!("{:#?}", tacky_program);
    }

    if compatibility.freestanding && target.os == crate::target::TargetOs::Linux {
        tacky::generator::place_private_helpers(&mut tacky_program);
    }

    if target.os == TargetOs::Linux {
        tacky::generator::prune_unused_visibility(&mut tacky_program);
        if compatibility.visibility != ElfVisibility::Default {
            apply_elf_visibility(&mut tacky_program, compatibility.visibility);
        }
    }
    if target.os == TargetOs::Linux
        && (compatibility.function_sections
            || compatibility.data_sections
            || !facts.readonly_objects.is_empty())
    {
        place_elf_sections(
            &mut tacky_program,
            *target,
            compatibility,
            &facts.readonly_objects,
        );
    }
    if compatibility.native_elf {
        let output = object.ok_or("--native-elf requires -c")?;
        if compatibility.kernel_code_model {
            return Err("--native-elf requires the small code model".into());
        }
        let bytes = backend::native::emit(
            &tacky_program,
            *target,
            origin,
            &debug_files,
            compatibility.regparm,
            compatibility.general_regs_only,
            compatibility.pic,
        )?;
        return std::fs::write(output, bytes)
            .map_err(|err| format!("could not write {output}: {err}"));
    }
    if target.arch.uses_llvm() {
        let machine = backend::llvm::Machine::new(*target, compatibility)?;
        let ir = machine.lower_with_debug(&tacky_program, &debug_files, opt_flags.any_enabled())?;
        if *stage == Stage::Codegen {
            print!("{ir}");
            return Ok(());
        }
        if dumps.asm_ir {
            eprint!("{ir}");
        }
        let bytes = machine.emit(&ir, object.is_some(), opt_flags.any_enabled())?;
        if let Some(output) = object {
            return std::fs::write(output, bytes)
                .map_err(|err| format!("could not write {output}: {err}"));
        }
        let assembly = std::path::Path::new(src_file).with_extension("s");
        let output = assembly.to_string_lossy();
        let tmp = temporary_assembly_filename(&output)?;
        let _guard = crate::tempfile::TempFile::new(&tmp);
        std::fs::write(&tmp, bytes).map_err(|err| format!("could not write {tmp}: {err}"))?;
        return publish_assembly(&tmp, &output);
    }

    // Generate assembly IR and emit
    let mut asm_program = if target.arch == crate::target::Arch::AArch64 {
        backend::aarch64::codegen::gen_with_options(
            &tacky_program,
            target,
            backend::aarch64::codegen::CodegenOptions {
                no_coalescing,
                general_regs_only: compatibility.general_regs_only,
                pic: compatibility.pic,
                optimize: opt_flags.any_enabled(),
                frame_pointer: compatibility.frame_pointer,
            },
        )?
    } else if (compatibility.general_regs_only || compatibility.kernel_code_model)
        && *target == Target::x86_64_linux()
    {
        backend::x86_64::codegen::gen_with_options(&tacky_program, target, no_coalescing, true)?
    } else {
        backend::codegen(&tacky_program, target, no_coalescing)?
    };
    if opt_flags.schedule && !dumps.debug_info {
        backend::schedule::run(&mut asm_program, target.arch);
    }
    if opt_flags.any_enabled()
        && !dumps.debug_info
        && !compatibility.freestanding
        && !compatibility.no_sibling_calls
    {
        backend::tail_call::run(&mut asm_program, &tacky_program);
    }
    if opt_flags.any_enabled() && target.arch == Arch::X86_64 && !dumps.debug_info {
        backend::x86_64::codegen::optimize(&mut asm_program);
    }
    validate_asm_program(&asm_program)?;
    if *stage == Stage::Codegen {
        println!("{:#?}", asm_program);
        return Ok(());
    }
    if dumps.asm_ir {
        eprintln!("{:#?}", asm_program);
    }

    let asm_filename = std::path::Path::new(src_file)
        .with_extension("s")
        .to_string_lossy()
        .into_owned();
    let temporary_asm_filename = temporary_assembly_filename(&asm_filename)?;
    let temporary_asm_guard = crate::tempfile::TempFile::new(&temporary_asm_filename);
    let emit_result = (|| -> Result<(), String> {
        backend::emit_with_options(
            &temporary_asm_filename,
            &asm_program,
            target,
            compatibility.kernel_code_model,
        )?;
        if dumps.debug_info {
            let info = if target.os == TargetOs::Linux {
                let mut data =
                    backend::dwarf::assembly(&tacky_program, &asm_program, &debug_files, *target)?;
                if compatibility.no_unwind_tables {
                    // Keep debugger unwind rules out of loadable kernel sections.
                    data.push_str("\n\t.cfi_sections .debug_frame\n");
                }
                data
            } else {
                String::new()
            };
            prepend_debug_files(&temporary_asm_filename, &debug_files, info)?;
        }
        if dumps.source_comments {
            prepend_source_comment(&temporary_asm_filename, src_file)?;
        }
        if let Some(output) = object {
            let machine = backend::llvm::Machine::new(*target, compatibility)?;
            let source = std::fs::read(&temporary_asm_filename)
                .map_err(|err| format!("could not read {temporary_asm_filename}: {err}"))?;
            let bytes = machine.assemble_for(&source, assembler_arch)?;
            std::fs::write(output, bytes)
                .map_err(|err| format!("could not write {output}: {err}"))?;
        } else {
            publish_assembly(&temporary_asm_filename, &asm_filename)?;
        }
        Ok(())
    })();
    drop(temporary_asm_guard);
    emit_result?;
    Ok(())
}

fn temporary_assembly_filename(assembly_filename: &str) -> Result<String, String> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let path = std::path::Path::new(assembly_filename);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("assembly.s");
    loop {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = path
            .with_file_name(format!(
                ".{name}.rnqcc-{}-{counter}.tmp",
                std::process::id()
            ))
            .to_string_lossy()
            .into_owned();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                drop(file);
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create temporary assembly {}: {}",
                    candidate, error
                ));
            }
        }
    }
}

fn publish_assembly(temporary_filename: &str, assembly_filename: &str) -> Result<(), String> {
    let existing_permissions = match std::fs::metadata(assembly_filename) {
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "could not inspect existing assembly {}: {}",
                assembly_filename, error
            ));
        }
    };
    if let Some(permissions) = existing_permissions {
        std::fs::set_permissions(temporary_filename, permissions).map_err(|error| {
            format!(
                "could not preserve permissions for {}: {}",
                assembly_filename, error
            )
        })?;
    }
    match std::fs::rename(temporary_filename, assembly_filename) {
        Ok(()) => Ok(()),
        Err(rename_error) => {
            #[cfg(windows)]
            {
                if std::fs::symlink_metadata(assembly_filename).is_ok() {
                    std::fs::remove_file(assembly_filename).map_err(|remove_error| {
                        format!(
                            "could not replace existing assembly {}: {}; initial rename failed: {}",
                            assembly_filename, remove_error, rename_error
                        )
                    })?;
                    return std::fs::rename(temporary_filename, assembly_filename).map_err(
                        |retry_error| {
                            format!(
                                "could not publish {} as {} after replacing the existing file: {}",
                                temporary_filename, assembly_filename, retry_error
                            )
                        },
                    );
                }
            }

            Err(format!(
                "could not publish {} as {}: {}",
                temporary_filename, assembly_filename, rename_error
            ))
        }
    }
}

/// Preserve valid UTF-8 and spell invalid bytes in literals as octal escapes.
/// This keeps raw execution bytes distinct from Unicode source characters.
pub fn decode_c_source_bytes(bytes: &[u8]) -> String {
    if let Ok(source) = std::str::from_utf8(bytes) {
        return source.to_string();
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Normal,
        String,
        Character,
        LineComment,
        BlockComment,
    }
    fn splice_end(bytes: &[u8], index: usize) -> Option<usize> {
        let newline = if bytes.get(index) == Some(&b'\\') {
            index + 1
        } else if bytes.get(index..index + 3) == Some(b"??/") {
            index + 3
        } else {
            return None;
        };
        let cr = match bytes.get(newline) {
            Some(b'\n') => false,
            Some(b'\r') => true,
            _ => return None,
        };
        let mut end = newline + 1;
        if cr && bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
        Some(end)
    }
    fn after_splices(bytes: &[u8], mut index: usize) -> usize {
        while let Some(end) = splice_end(bytes, index) {
            index = end;
        }
        index
    }
    let mut out = String::with_capacity(bytes.len());
    let mut state = State::Normal;
    let mut escaped = false;
    let mut previous = None;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii() {
            // Splicing precedes comment and literal recognition in C. Keep
            // the original spelling in the output but don't let a spliced
            // newline terminate a line comment or change escape state.
            if let Some(end) = splice_end(bytes, i) {
                out.push_str(std::str::from_utf8(&bytes[i..end]).unwrap());
                i = end;
                continue;
            }
            if bytes.get(i..i + 3) == Some(b"??/") {
                if matches!(state, State::String | State::Character) {
                    escaped = !escaped;
                }
                out.push_str("??/");
                previous = Some(b'\\');
                i += 3;
                continue;
            }
            let logical_next_index = after_splices(bytes, i + 1);
            let logical_next = bytes.get(logical_next_index).copied();
            if state == State::Normal && byte == b'/' && matches!(logical_next, Some(b'/' | b'*')) {
                state = if logical_next == Some(b'/') {
                    State::LineComment
                } else {
                    State::BlockComment
                };
                out.push_str(std::str::from_utf8(&bytes[i..=logical_next_index]).unwrap());
                previous = logical_next;
                i = logical_next_index + 1;
                continue;
            }
            if state == State::BlockComment && byte == b'*' && logical_next == Some(b'/') {
                out.push_str(std::str::from_utf8(&bytes[i..=logical_next_index]).unwrap());
                state = State::Normal;
                previous = logical_next;
                i = logical_next_index + 1;
                continue;
            }
            match state {
                State::Normal if byte == b'"' => state = State::String,
                State::Normal
                    if byte == b'\''
                        && !(previous.is_some_and(|ch: u8| ch.is_ascii_hexdigit())
                            && logical_next.is_some_and(|ch| ch.is_ascii_hexdigit())) =>
                {
                    state = State::Character
                }
                State::String | State::Character if escaped => escaped = false,
                State::String | State::Character if byte == b'\\' => escaped = true,
                State::String if byte == b'"' => state = State::Normal,
                State::Character if byte == b'\'' => state = State::Normal,
                State::LineComment if matches!(byte, b'\n' | b'\r') => state = State::Normal,
                _ => {}
            }
            out.push(char::from(byte));
            previous = Some(byte);
            i += 1;
            continue;
        }
        let width = if byte & 0xe0 == 0xc0 {
            2
        } else if byte & 0xf0 == 0xe0 {
            3
        } else if byte & 0xf8 == 0xf0 {
            4
        } else {
            1
        };
        if let Some(text) = bytes
            .get(i..i + width)
            .and_then(|slice| std::str::from_utf8(slice).ok())
        {
            out.push_str(text);
            i += width;
        } else {
            if matches!(state, State::String | State::Character) && !escaped {
                use std::fmt::Write as _;
                let _ = write!(out, "\\{byte:03o}");
            } else {
                out.push(char::from(byte));
                escaped = false;
            }
            i += 1;
        }
        previous = None;
    }
    out
}

struct MappedSource {
    source: String,
    line_map: Vec<lex::SourceLineMapping>,
}

struct PreprocessorLineMarker {
    line: usize,
    file: Option<String>,
}

struct LineMarkerFilename {
    file: String,
}

fn strip_preprocessor_line_markers_with_map(source: &str) -> MappedSource {
    let mut out = String::with_capacity(source.len());
    let mut line_map = Vec::new();
    let mut logical_file: Option<String> = None;
    let mut next_logical_line = 1usize;

    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if is_preprocessor_line_marker(trimmed) {
            if let Some(marker) = parse_preprocessor_line_marker(trimmed) {
                next_logical_line = marker.line;
                if let Some(file) = marker.file {
                    logical_file = Some(file);
                }
            }
            if line.ends_with('\n') {
                out.push('\n');
                line_map.push(lex::SourceLineMapping {
                    file: logical_file.clone(),
                    line: next_logical_line,
                });
            }
        } else {
            out.push_str(line);
            line_map.push(lex::SourceLineMapping {
                file: logical_file.clone(),
                line: next_logical_line,
            });
            next_logical_line = next_logical_line.saturating_add(1);
        }
    }
    MappedSource {
        source: out,
        line_map,
    }
}

fn is_preprocessor_line_marker(trimmed_line: &str) -> bool {
    if let Some(rest) = trimmed_line.strip_prefix("#line") {
        return match rest.chars().next() {
            Some(ch) => ch.is_ascii_whitespace(),
            None => true,
        };
    }
    let Some(rest) = trimmed_line.strip_prefix('#') else {
        return false;
    };
    rest.trim_start()
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_digit())
}

fn parse_preprocessor_line_marker(trimmed_line: &str) -> Option<PreprocessorLineMarker> {
    let rest = if let Some(rest) = trimmed_line.strip_prefix("#line") {
        rest
    } else {
        trimmed_line.strip_prefix('#')?
    };
    let rest = rest.trim_start();
    let digits_len = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .map(char::len_utf8)
        .sum::<usize>();
    if digits_len == 0 {
        return None;
    }
    let line = rest[..digits_len].parse::<usize>().ok()?;
    let rest = rest[digits_len..].trim_start();
    let file = rest
        .strip_prefix('"')
        .and_then(|rest| parse_line_marker_filename(rest).map(|filename| filename.file));
    Some(PreprocessorLineMarker { line, file })
}

fn parse_line_marker_filename(rest: &str) -> Option<LineMarkerFilename> {
    let mut file = String::with_capacity(rest.len());
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            file.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return Some(LineMarkerFilename { file }),
            _ => file.push(ch),
        }
    }
    None
}

fn render_lex_error(source: &str, line_map: &[lex::SourceLineMapping], error: &str) -> String {
    let Some(offset) = lex_error_offset(error) else {
        return format!("lex failed: {}", error);
    };
    let lexer = lex::Lexer::with_line_map(source, line_map.to_vec());
    let span = lexer.span_for_offsets(offset, offset);
    let location = match &span.start.file {
        Some(file) => format!("{}:{}:{}", file, span.start.line, span.start.column),
        None => format!("{}:{}", span.start.line, span.start.column),
    };
    format!("lex failed at {}: {}", location, error)
}

fn lex_error_offset(error: &str) -> Option<usize> {
    let marker = "position ";
    let start = error.find(marker)? + marker.len();
    let digits: String = error[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn prepend_debug_files(
    assembly: &str,
    files: &indexmap::IndexSet<String>,
    mut text: String,
) -> Result<(), String> {
    use std::fmt::Write;
    for (index, file) in files.iter().enumerate() {
        let name = file
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        writeln!(&mut text, "\t.file {} \"{}\"", index + 1, name).unwrap();
    }
    let mut bytes = text.into_bytes();
    bytes.extend(std::fs::read(assembly).map_err(|e| e.to_string())?);
    std::fs::write(assembly, bytes).map_err(|e| e.to_string())
}

fn prepend_source_comment(asm_filename: &str, src_file: &str) -> Result<(), String> {
    let body = std::fs::read_to_string(asm_filename)
        .map_err(|err| format!("could not read {}: {}", asm_filename, err))?;
    let comment = format!("# rnqcc source: {}\n", src_file);
    let mut output = String::with_capacity(comment.len() + body.len());
    output.push_str(&comment);
    output.push_str(&body);
    std::fs::write(asm_filename, output)
        .map_err(|err| format!("could not write {}: {}", asm_filename, err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    static PUBLICATION_TEST_ID: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn source_decoder_preserves_unicode_and_raw_bytes_in_literals() {
        let source =
            b"/* \" */ int n = 0xca'fe; const char *s = \"\xc3\xa9\xff\"; // '\nchar c = '\x80';\n";
        let decoded = decode_c_source_bytes(source);
        assert_eq!(
            decoded,
            "/* \" */ int n = 0xca'fe; const char *s = \"é\\377\"; // '\nchar c = '\\200';\n"
        );
    }

    #[test]
    fn source_decoder_keeps_spliced_line_comments_intact() {
        let source = b"// ignored \\\n \" still in comment\nconst char *s = \"\xff\";\n";
        let decoded = decode_c_source_bytes(source);
        assert_eq!(
            decoded,
            "// ignored \\\n \" still in comment\nconst char *s = \"\\377\";\n"
        );
    }

    #[test]
    fn source_decoder_recognizes_comment_delimiters_and_digits_across_splices() {
        let source =
            b"/\\\n/ \" ignored\n/\\\n* '\\n *\\\n/ int n = 1\\\n'234; char *s = \"\xff\";\n";
        let decoded = decode_c_source_bytes(source);
        assert!(decoded.contains("char *s = \"\\377\";"), "{decoded}");
    }

    #[test]
    fn source_decoder_tracks_trigraph_splices_and_escapes() {
        let source = b"/??/\n/ \" ignored\nconst char *s = \"a??/\"b\xff\";\n";
        let decoded = decode_c_source_bytes(source);
        assert_eq!(
            decoded,
            "/??/\n/ \" ignored\nconst char *s = \"a??/\"b\\377\";\n"
        );
    }

    fn require_err<T>(result: Result<T, String>, context: &str) -> Result<String, String> {
        match result {
            Ok(_) => Err(format!("{context} unexpectedly succeeded")),
            Err(err) => Ok(err),
        }
    }

    #[test]
    fn assembly_publication_reserves_unique_temporary_paths() -> Result<(), String> {
        let id = PUBLICATION_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let assembly = std::env::temp_dir().join(format!(
            "rnqcc-assembly-publication-{}-{id}.s",
            std::process::id()
        ));
        let assembly = assembly.to_string_lossy().into_owned();
        let first = temporary_assembly_filename(&assembly)?;
        let second = temporary_assembly_filename(&assembly)?;
        assert_ne!(first, second);

        let first_guard = crate::tempfile::TempFile::new(&first);
        let second_guard = crate::tempfile::TempFile::new(&second);
        std::fs::write(&first, "new assembly\n").map_err(|err| err.to_string())?;
        std::fs::write(&assembly, "old assembly\n").map_err(|err| err.to_string())?;
        let assembly_guard = crate::tempfile::TempFile::new(&assembly);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&assembly)
                .map_err(|err| err.to_string())?
                .permissions();
            permissions.set_mode(0o600);
            std::fs::set_permissions(&assembly, permissions).map_err(|err| err.to_string())?;
        }
        publish_assembly(&first, &assembly)?;
        assert_eq!(
            std::fs::read_to_string(&assembly).map_err(|err| err.to_string())?,
            "new assembly\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&assembly)
                    .map_err(|err| err.to_string())?
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert!(!std::path::Path::new(&first).exists());
        drop(first_guard);
        drop(second_guard);
        drop(assembly_guard);
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_missing_jump_label() -> Result<(), String> {
        let program = TackyProgram {
            top_level: vec![TackyTopLevel::Function(TackyFunction {
                name: "main".to_string(),
                return_type: CType::Int,
                params: Vec::new(),
                global: true,
                body: vec![TackyInstr::Jump("missing".to_string())],
                stack_params: HashSet::new(),
                memory_param_blocks: Vec::new(),
                struct_param_groups: Vec::new(),
                hfa_param_groups: Vec::new(),
                return_hfa: None,
                variadic: false,
                hidden_return: false,
            })],
            global_vars: HashSet::new(),
            extern_vars: HashSet::new(),
            thread_local_vars: HashSet::new(),
            symbol_types: Default::default(),
            object_types: Default::default(),
            symbol_alignments: Default::default(),
            short_vectors: Default::default(),
            array_sizes: Default::default(),
            struct_defs: Default::default(),
            var_struct_tags: Default::default(),
        };

        let err = require_err(
            validate_tacky_program(&program),
            "validator should reject bad label",
        )?;
        assert!(err.contains("undefined TACKY label"));
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_duplicate_labels() -> Result<(), String> {
        let program = TackyProgram {
            top_level: vec![TackyTopLevel::Function(TackyFunction {
                name: "main".to_string(),
                return_type: CType::Int,
                params: Vec::new(),
                global: true,
                body: vec![
                    TackyInstr::Label("duplicate".to_string()),
                    TackyInstr::Label("duplicate".to_string()),
                ],
                stack_params: HashSet::new(),
                memory_param_blocks: Vec::new(),
                struct_param_groups: Vec::new(),
                hfa_param_groups: Vec::new(),
                return_hfa: None,
                variadic: false,
                hidden_return: false,
            })],
            global_vars: HashSet::new(),
            extern_vars: HashSet::new(),
            thread_local_vars: HashSet::new(),
            symbol_types: Default::default(),
            object_types: Default::default(),
            symbol_alignments: Default::default(),
            short_vectors: Default::default(),
            array_sizes: Default::default(),
            struct_defs: Default::default(),
            var_struct_tags: Default::default(),
        };

        let err = require_err(
            validate_tacky_program(&program),
            "validator should reject duplicate TACKY labels",
        )?;
        assert!(err.contains("duplicate TACKY label"));
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_duplicate_labels_across_functions() -> Result<(), String> {
        let function = |name: &str| {
            TackyTopLevel::Function(TackyFunction {
                name: name.to_string(),
                return_type: CType::Int,
                params: Vec::new(),
                global: true,
                body: vec![TackyInstr::Label("shared".to_string())],
                stack_params: HashSet::new(),
                memory_param_blocks: Vec::new(),
                struct_param_groups: Vec::new(),
                hfa_param_groups: Vec::new(),
                return_hfa: None,
                variadic: false,
                hidden_return: false,
            })
        };
        let program = TackyProgram {
            top_level: vec![function("first"), function("second")],
            global_vars: HashSet::new(),
            extern_vars: HashSet::new(),
            thread_local_vars: HashSet::new(),
            symbol_types: Default::default(),
            object_types: Default::default(),
            symbol_alignments: Default::default(),
            short_vectors: Default::default(),
            array_sizes: Default::default(),
            struct_defs: Default::default(),
            var_struct_tags: Default::default(),
        };

        let err = require_err(
            validate_tacky_program(&program),
            "validator should reject cross-function duplicate TACKY labels",
        )?;
        assert!(err.contains("duplicate TACKY label"));
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_undefined_nonlocal_label_references() -> Result<(), String> {
        let instructions = vec![
            TackyInstr::NonlocalJump("missing".to_string()),
            TackyInstr::LoadLabelAddress(
                "missing".to_string(),
                TackyVal::Var("target".to_string()),
            ),
        ];

        for instruction in instructions {
            let program = TackyProgram {
                top_level: vec![TackyTopLevel::Function(TackyFunction {
                    name: "main".to_string(),
                    return_type: CType::Int,
                    params: Vec::new(),
                    global: true,
                    body: vec![instruction],
                    stack_params: HashSet::new(),
                    memory_param_blocks: Vec::new(),
                    struct_param_groups: Vec::new(),
                    hfa_param_groups: Vec::new(),
                    return_hfa: None,
                    variadic: false,
                    hidden_return: false,
                })],
                global_vars: HashSet::new(),
                extern_vars: HashSet::new(),
                thread_local_vars: HashSet::new(),
                symbol_types: Default::default(),
                object_types: Default::default(),
                symbol_alignments: Default::default(),
                short_vectors: Default::default(),
                array_sizes: Default::default(),
                struct_defs: Default::default(),
                var_struct_tags: Default::default(),
            };
            let err = require_err(
                validate_tacky_program(&program),
                "validator should reject undefined nonlocal label reference",
            )?;
            assert!(err.contains("undefined TACKY label"));
        }
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_overflowing_argument_group_ranges() -> Result<(), String> {
        let program = TackyProgram {
            top_level: vec![TackyTopLevel::Function(TackyFunction {
                name: "main".to_string(),
                return_type: CType::Int,
                params: Vec::new(),
                global: true,
                body: vec![TackyInstr::FunCall {
                    name: "callee".to_string(),
                    args: Vec::new(),
                    dst: TackyVal::Var("result".to_string()),
                    stack_arg_indices: HashSet::new(),
                    memory_arg_blocks: Vec::new(),
                    struct_arg_groups: vec![(usize::MAX, 1, vec![false])],
                    hfa_arg_groups: Vec::new(),
                    aligned_arg_groups: Vec::new(),
                    variadic: false,
                    fixed_flat_arg_count: 0,
                    hidden_return: false,
                    indirect: false,
                }],
                stack_params: HashSet::new(),
                memory_param_blocks: Vec::new(),
                struct_param_groups: Vec::new(),
                hfa_param_groups: Vec::new(),
                return_hfa: None,
                variadic: false,
                hidden_return: false,
            })],
            global_vars: HashSet::new(),
            extern_vars: HashSet::new(),
            thread_local_vars: HashSet::new(),
            symbol_types: Default::default(),
            object_types: Default::default(),
            symbol_alignments: Default::default(),
            short_vectors: Default::default(),
            array_sizes: Default::default(),
            struct_defs: Default::default(),
            var_struct_tags: Default::default(),
        };

        let err = require_err(
            validate_tacky_program(&program),
            "validator should reject overflowing argument range",
        )?;
        assert!(err.contains("invalid struct argument group"));
        Ok(())
    }

    #[test]
    fn tacky_validator_rejects_nonassignable_special_destinations() -> Result<(), String> {
        let invalid_destination = TackyVal::Constant(0);
        let instructions = vec![
            TackyInstr::FrameAddress {
                dst: invalid_destination.clone(),
            },
            TackyInstr::LoadLabelAddress("label".to_string(), invalid_destination.clone()),
            TackyInstr::VaStart {
                dst: invalid_destination.clone(),
            },
            TackyInstr::AtomicFetch {
                op: TackyBinaryOp::Add,
                ptr: TackyVal::Constant(0),
                arg: TackyVal::Constant(1),
                return_old: false,
                dst: invalid_destination.clone(),
            },
            TackyInstr::AtomicExchange {
                ptr: TackyVal::Constant(0),
                value: TackyVal::Constant(1),
                dst: invalid_destination.clone(),
            },
            TackyInstr::AtomicCompareExchange {
                ptr: TackyVal::Constant(0),
                expected: TackyVal::Constant(1),
                desired: TackyVal::Constant(2),
                dst: invalid_destination.clone(),
            },
            TackyInstr::AtomicCompareSwap {
                ptr: TackyVal::Constant(0),
                expected: TackyVal::Constant(1),
                desired: TackyVal::Constant(2),
                return_old: false,
                dst: invalid_destination,
            },
        ];

        for instruction in instructions {
            let program = TackyProgram {
                top_level: vec![TackyTopLevel::Function(TackyFunction {
                    name: "main".to_string(),
                    return_type: CType::Int,
                    params: Vec::new(),
                    global: true,
                    body: vec![TackyInstr::Label("label".to_string()), instruction],
                    stack_params: HashSet::new(),
                    memory_param_blocks: Vec::new(),
                    struct_param_groups: Vec::new(),
                    hfa_param_groups: Vec::new(),
                    return_hfa: None,
                    variadic: false,
                    hidden_return: false,
                })],
                global_vars: HashSet::new(),
                extern_vars: HashSet::new(),
                thread_local_vars: HashSet::new(),
                symbol_types: Default::default(),
                object_types: Default::default(),
                symbol_alignments: Default::default(),
                short_vectors: Default::default(),
                array_sizes: Default::default(),
                struct_defs: Default::default(),
                var_struct_tags: Default::default(),
            };
            let err = require_err(
                validate_tacky_program(&program),
                "validator should reject non-assignable special destination",
            )?;
            assert!(err.contains("non-assignable TACKY destination"));
        }
        Ok(())
    }

    #[test]
    fn asm_validator_rejects_unresolved_pseudos() -> Result<(), String> {
        let instructions = vec![
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Pseudo("tmp".to_string()),
                AsmOperand::Reg(Reg::AX),
            ),
            AsmInstr::JmpIndirect(AsmOperand::Pseudo("jump_target".to_string())),
            AsmInstr::CopyToStackArg {
                src_ptr: AsmOperand::Pseudo("src_ptr".to_string()),
                dst_offset: 0,
                size: 8,
            },
            AsmInstr::AtomicExchange(
                AsmType::Quadword,
                AsmOperand::Pseudo("atomic_value".to_string()),
            ),
            AsmInstr::Fld(AsmType::Double, AsmOperand::Pseudo("floating".to_string())),
        ];

        for instruction in instructions {
            let program = AsmProgram {
                debug_frames: Default::default(),
                top_level: vec![AsmTopLevel::Function(AsmFunction {
                    alignment: 1,
                    name: "main".to_string(),
                    global: true,
                    instructions: vec![instruction],
                })],
            };
            let err = require_err(
                validate_asm_program(&program),
                "validator should reject pseudos",
            )?;
            assert!(err.contains("unresolved pseudo operand"));
        }
        Ok(())
    }

    #[test]
    fn asm_validator_rejects_undefined_label_addresses() -> Result<(), String> {
        let instructions = vec![AsmInstr::LoadLabelAddress(
            "missing".to_string(),
            AsmOperand::Reg(Reg::AX),
        )];

        for instruction in instructions {
            let program = AsmProgram {
                debug_frames: Default::default(),
                top_level: vec![AsmTopLevel::Function(AsmFunction {
                    alignment: 1,
                    name: "main".to_string(),
                    global: true,
                    instructions: vec![instruction],
                })],
            };
            let err = require_err(
                validate_asm_program(&program),
                "validator should reject an undefined assembly label reference",
            )?;
            assert!(err.contains("undefined assembly label"));
        }
        Ok(())
    }

    #[test]
    fn asm_validator_rejects_duplicate_labels() -> Result<(), String> {
        let program = AsmProgram {
            debug_frames: Default::default(),
            top_level: vec![AsmTopLevel::Function(AsmFunction {
                alignment: 1,
                name: "main".to_string(),
                global: true,
                instructions: vec![
                    AsmInstr::Label("duplicate".to_string()),
                    AsmInstr::Label("duplicate".to_string()),
                ],
            })],
        };

        let err = require_err(
            validate_asm_program(&program),
            "validator should reject duplicate assembly labels",
        )?;
        assert!(err.contains("duplicate assembly label"));
        Ok(())
    }

    #[test]
    fn asm_validator_rejects_duplicate_labels_across_functions() -> Result<(), String> {
        let function = |name: &str| {
            AsmTopLevel::Function(AsmFunction {
                alignment: 1,
                name: name.to_string(),
                global: true,
                instructions: vec![AsmInstr::Label("shared".to_string())],
            })
        };
        let program = AsmProgram {
            debug_frames: Default::default(),
            top_level: vec![function("first"), function("second")],
        };

        let err = require_err(
            validate_asm_program(&program),
            "validator should reject cross-function duplicate assembly labels",
        )?;
        assert!(err.contains("duplicate assembly label"));
        Ok(())
    }

    #[test]
    fn maps_preprocessor_line_markers_to_logical_source_locations() -> Result<(), String> {
        let source = "# 1 \"input.c\"\n#line 20 \"generated.c\"\nint main(void) { return 0; }\n";
        let mapped = strip_preprocessor_line_markers_with_map(source);
        let tokens = lex::lex_spanned_with_line_map(&mapped.source, mapped.line_map)?;
        let first = tokens
            .first()
            .ok_or_else(|| "expected token after line markers".to_string())?;

        assert_eq!(first.span.start.file.as_deref(), Some("generated.c"));
        assert_eq!(first.span.start.line, 20);
        assert_eq!(first.span.start.column, 1);
        Ok(())
    }

    #[test]
    fn renders_lex_errors_with_logical_line_marker_locations() {
        let source = "# 40 \"generated.c\"\n@\n";
        let mapped = strip_preprocessor_line_markers_with_map(source);
        let err = lex::lex_spanned_with_line_map(&mapped.source, mapped.line_map.clone())
            .expect_err("lexing should fail");

        assert_eq!(
            render_lex_error(&mapped.source, &mapped.line_map, &err),
            "lex failed at generated.c:40:1: unexpected character '@' at position 1"
        );
    }
}
