// ============================================================
// Shared backend types (AsmType, Reg, XmmReg, etc.)
// ============================================================
// These types are shared between x86_64 and AArch64 backends.

use crate::types::{
    AsmProgram, AsmTopLevel, CType, StaticInit, SymbolAttribute, TackyBinaryOp, TackyFunction,
    TackyInstr, TackyVal,
};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};
use std::io;

pub(crate) fn static_init_total_size(init_values: &[StaticInit]) -> io::Result<usize> {
    init_values.iter().try_fold(0usize, |size, init| {
        size.checked_add(init.byte_size()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "static initializer size overflows",
            )
        })
    })
}

/// Split a signed 128-bit integer into low and high 64-bit halves.
pub fn i128_parts_signed(value: i128) -> (i64, i64) {
    (value as i64, (value >> 64) as i64)
}

/// Split an unsigned 128-bit integer into low and high 64-bit halves.
pub fn i128_parts_unsigned(value: u128) -> (i64, i64) {
    (value as u64 as i64, (value >> 64) as u64 as i64)
}

/// Variables that may be accessed indirectly and so cannot live purely in a
/// register: every static/global var plus any local whose address is taken.
/// ABI-independent, shared by both backends.
///
/// The globals are borrowed: a program can have thousands, and this is built
/// for every function.
pub struct AliasedVars<'a> {
    address_taken: HashSet<&'a str>,
    globals: &'a HashSet<String>,
}

impl<'a> AliasedVars<'a> {
    pub fn new(body: &'a [TackyInstr], globals: &'a HashSet<String>) -> Self {
        let address_taken = body.iter().filter_map(|instr| match instr {
            TackyInstr::GetAddress {
                src: TackyVal::Var(name),
                ..
            }
            // A representation read or write refers to the object's actual
            // bytes even when the object has a scalar type. Allocate one
            // memory home shared by those accesses and ordinary copies.
            | TackyInstr::CopyFromOffset { src_name: name, .. }
            | TackyInstr::CopyToOffset { dst_name: name, .. } => Some(name.as_str()),
            _ => None,
        });
        Self {
            address_taken: address_taken.collect(),
            globals,
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.address_taken.contains(name) || self.globals.contains(name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AsmType {
    Byte,       // 1-byte char
    Word,       // 16-bit short
    Longword,   // 32-bit int
    Quadword,   // 64-bit long
    Octword,    // 128-bit integer
    Float,      // 32-bit float (XMM)
    Double,     // 64-bit float (XMM)
    LongDouble, // 16 bytes: x87 extended, binary128 or a vector register
    Vector256,  // 32 bytes in an AVX register
}

impl From<crate::types::CType> for AsmType {
    fn from(t: crate::types::CType) -> Self {
        match t {
            CType::Char | CType::SChar | CType::UnsignedPlainChar | CType::UChar | CType::Bool => {
                AsmType::Byte
            }
            CType::Short | CType::UShort => AsmType::Word,
            CType::Int | CType::UInt => AsmType::Longword,
            CType::Long | CType::ULong | CType::Pointer => AsmType::Quadword,
            CType::Int128 | CType::UInt128 => AsmType::Octword,
            CType::Float => AsmType::Float,
            CType::Double => AsmType::Double,
            CType::LongDouble | CType::Vector128 => AsmType::LongDouble,
            CType::Vector256 => AsmType::Vector256,
            CType::Void => AsmType::Longword,
            CType::Struct => AsmType::Longword, // struct size tracked separately
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmmReg {
    XMM0,
    XMM1,
    XMM2,
    XMM3,
    XMM4,
    XMM5,
    XMM6,
    XMM7,
    XMM8,
    XMM9,
    XMM10,
    XMM11,
    XMM12,
    XMM13,
    XMM14,
    XMM15,
    // AArch64 only.
    XMM16,
    XMM17,
    XMM18,
    XMM19,
    XMM20,
    XMM21,
    XMM22,
    XMM23,
    XMM24,
    XMM25,
    XMM26,
    XMM27,
    XMM28,
    XMM29,
    XMM30,
    XMM31,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reg {
    AX,
    BX,
    CX,
    DX,
    DI,
    SI,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
    /// AAPCS64 nonvolatile x19-x28. x18 is reserved by the platform.
    ArmSaved(u8),
    SP,
    BP,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsModel {
    LocalExec,
    Descriptor,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AsmOperand {
    Imm(i64),
    Reg(Reg),
    Xmm(XmmReg),
    Pseudo(String),
    /// Aggregate object at byte offset (for arrays/structs)
    PseudoMem(String, i32),
    Stack(i64),
    StackArg(i32),
    Data(String),
    /// Reference to a global defined in another translation unit. Needs
    /// GOT-indirect access on Mach-O and position-independent ELF.
    ExternData(String),
    /// Register-indirect memory operand with displacement
    Indirect(Reg, i64),
    TlsData(String, i32, TlsModel),
    /// Indexed addressing: base_reg + index_reg * scale
    Indexed(Reg, Reg, i32),
}

#[derive(Debug, Clone)]
pub enum AsmUnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
pub enum AsmBinaryOp {
    Add,
    AddSetFlags,
    Adc,
    Sub,
    SubSetFlags,
    Sbb,
    Mul,
    Imul,
    Div,
    Idiv,
    SDiv,
    UDiv,
    DivDouble,
    And,
    Nand,
    Or,
    Xor,
    Sal,
    Sar,
    Shr,
    Cmp,
    Test,
    SetCC,
}

#[derive(Debug, Clone)]
pub enum AsmX87BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Cmp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CondCode {
    E,
    NE,
    L,
    LE,
    G,
    GE,
    // Unsigned
    A,
    AE,
    B,
    BE,
    P,
    NP,
    S,
    NS,
}

/// A GNU inline asm operand after register assignment.
#[derive(Debug, Clone, PartialEq)]
pub enum InlineAsmArg {
    Reg(Reg, AsmType),
    Xmm(XmmReg, AsmType),
    /// Memory operand whose address is held in the register.
    Mem(Reg),
    Imm(i64),
    /// An operand already spelled as assembly.
    Text(String),
    Symbol(String, i64),
    StackPointer,
    /// x86-64 `b` constraint: the value travels through `scratch` and the
    /// emitter swaps it into the callee-saved `%rbx` around the template.
    X86Rbx {
        scratch: Reg,
        ty: AsmType,
        input: bool,
        output: bool,
    },
}

/// See [`crate::types::TackyVector`]. A tied first argument has already been
/// moved to `dst` and is absent from `args`, whose numbering then starts at 2.
#[derive(Debug, Clone)]
pub struct VectorInstr {
    pub template: String,
    pub tied: bool,
    pub args: Vec<(AsmType, AsmOperand)>,
    pub dst: (AsmType, AsmOperand),
}

impl VectorInstr {
    /// Whether this only renames a register, whose upper part does not matter.
    pub fn is_identity(&self) -> bool {
        matches!(
            self.template.as_str(),
            "fmov %d0, %d1" | "fmov %s0, %s1" | "movaps %1, %0"
        ) && matches!(self.args.as_slice(), [(_, arg)] if *arg == self.dst.1)
            && matches!(self.dst.0, AsmType::Float | AsmType::Double)
    }

    /// Whether `dst` is written before the last argument is read.
    pub fn early_clobber(&self) -> bool {
        // `.arch_extension` only announces the instruction after it.
        let instructions = match self.template.split_once('\n') {
            Some((first, rest)) if first.starts_with('.') => rest,
            _ => &self.template,
        };
        instructions.contains(['\n', ';'])
    }

    /// Lower to an instruction, preceded by any moves it needs.
    pub fn lower(
        vector: &crate::types::TackyVector,
        operand_of: &mut dyn FnMut(&crate::types::TackyVal) -> Result<AsmOperand, String>,
        type_of: &mut dyn FnMut(&crate::types::TackyVal) -> Result<AsmType, String>,
        vector_scratch: XmmReg,
        out: &mut Vec<AsmInstr>,
    ) -> Result<(), String> {
        let dst = (type_of(&vector.dst)?, operand_of(&vector.dst)?);
        let mut integer_scratch = [Reg::R10, Reg::R11].into_iter();
        let mut args = Vec::with_capacity(vector.args.len());
        for (index, value) in vector.args.iter().enumerate() {
            let ty = type_of(value)?;
            let mut operand = operand_of(value)?;
            if index == 0 && vector.tied {
                args.push((ty, operand));
                continue;
            }
            let scratch = if matches!(operand, AsmOperand::Imm(_)) {
                AsmOperand::Reg(
                    integer_scratch
                        .next()
                        .ok_or("too many constant operands for a vector instruction")?,
                )
            } else if vector.tied && operand == dst.1 {
                // Overwritten by the first argument.
                AsmOperand::Xmm(vector_scratch)
            } else {
                args.push((ty, operand));
                continue;
            };
            out.push(AsmInstr::Mov(ty, operand, scratch.clone()));
            operand = scratch;
            args.push((ty, operand));
        }
        if vector.tied {
            let (ty, first) = args.remove(0);
            out.push(AsmInstr::Mov(ty, first, dst.1.clone()));
        }
        out.push(AsmInstr::Vector(Box::new(VectorInstr {
            template: vector.template.clone(),
            tied: vector.tied,
            args,
            dst,
        })));
        Ok(())
    }

    /// The instruction in the form the template emitters take. `memory` spells
    /// an operand that found no register, which only the last one may lack.
    pub fn to_inline_asm(
        &self,
        memory: &mut dyn FnMut(AsmType, &AsmOperand) -> Option<String>,
    ) -> Result<InlineAsmInstr, String> {
        let mut register = |(ty, operand): &(AsmType, AsmOperand)| match operand {
            AsmOperand::Reg(reg) => Ok(InlineAsmArg::Reg(*reg, *ty)),
            AsmOperand::Xmm(reg) => Ok(InlineAsmArg::Xmm(*reg, *ty)),
            other => memory(*ty, other)
                .map(InlineAsmArg::Text)
                .ok_or_else(|| format!("vector operand {other:?} is not a register")),
        };
        let mut args = vec![register(&self.dst)?];
        if self.tied {
            args.push(register(&self.dst)?);
        }
        for arg in &self.args {
            args.push(register(arg)?);
        }
        Ok(InlineAsmInstr {
            precise_clobbers: true,
            template: self.template.clone(),
            names: vec![None; args.len()],
            args,
            reads: Vec::new(),
            writes: Vec::new(),
            saved_clobbers: Vec::new(),
            basic: false,
        })
    }

    /// Give operands left in memory a register around the instruction.
    pub fn legalize(mut self, vector_scratch: &[XmmReg], out: &mut Vec<AsmInstr>) {
        let in_register =
            |operand: &AsmOperand| matches!(operand, AsmOperand::Reg(_) | AsmOperand::Xmm(_));
        let is_vector = |ty: AsmType| {
            matches!(
                ty,
                AsmType::Float | AsmType::Double | AsmType::LongDouble | AsmType::Vector256
            )
        };
        let used = |operand: AsmOperand, this: &Self| this.args.iter().any(|arg| arg.1 == operand);
        let mut vectors: Vec<AsmOperand> = vector_scratch
            .iter()
            .map(|&reg| AsmOperand::Xmm(reg))
            .filter(|reg| !used(reg.clone(), &self))
            .collect();
        let mut integers: Vec<AsmOperand> = [Reg::R11, Reg::R10]
            .into_iter()
            .map(AsmOperand::Reg)
            .filter(|reg| !used(reg.clone(), &self))
            .collect();
        let mut store = None;
        if !in_register(&self.dst.1) {
            let pool = if is_vector(self.dst.0) {
                &mut vectors
            } else {
                &mut integers
            };
            // An untied result may share a register with an argument.
            let exclusive = self.tied || self.early_clobber();
            let register = if exclusive {
                pool.pop()
            } else {
                pool.last().cloned()
            };
            if let Some(register) = register {
                let home = std::mem::replace(&mut self.dst.1, register.clone());
                if self.tied {
                    out.push(AsmInstr::Mov(self.dst.0, home.clone(), register.clone()));
                }
                store = Some(AsmInstr::Mov(self.dst.0, register, home));
            }
        }
        for (ty, operand) in &mut self.args {
            if !in_register(operand) {
                let pool = if is_vector(*ty) {
                    &mut vectors
                } else {
                    &mut integers
                };
                if let Some(register) = pool.pop() {
                    out.push(AsmInstr::Mov(*ty, operand.clone(), register.clone()));
                    *operand = register;
                }
            }
        }
        out.push(AsmInstr::Vector(Box::new(self)));
        out.extend(store);
    }
}

#[derive(Debug, Clone)]
pub struct InlineAsmInstr {
    pub precise_clobbers: bool,
    pub template: String,
    pub args: Vec<InlineAsmArg>,
    pub names: Vec<Option<String>>,
    /// Registers the template reads (inputs and memory addresses).
    pub reads: Vec<AsmOperand>,
    /// Registers the template writes (outputs).
    pub writes: Vec<AsmOperand>,
    /// Callee-saved registers named in the clobber list, by assembler name;
    /// the emitter saves and restores them around the template.
    pub saved_clobbers: Vec<String>,
    pub basic: bool,
}

#[derive(Debug, Clone)]
pub enum AsmInstr {
    SourceLine(crate::types::SourcePosition),
    InlineAsm(Box<InlineAsmInstr>),
    Vector(Box<VectorInstr>),
    Mov(AsmType, AsmOperand, AsmOperand),
    Movsx(AsmType, AsmType, AsmOperand, AsmOperand), // (src_type, dst_type, src, dst) sign-extend
    MovZeroExtend(AsmType, AsmType, AsmOperand, AsmOperand), // (src_type, dst_type, src, dst) zero-extend
    Unary(AsmType, AsmUnaryOp, AsmOperand),
    Binary(AsmType, AsmBinaryOp, AsmOperand, AsmOperand),
    MulFull(AsmType, AsmOperand), // RDX:RAX = RAX * operand
    Idiv(AsmType, AsmOperand),
    Div(AsmType, AsmOperand), // unsigned division
    Cdq(AsmType),             // Longword=cdq, Quadword=cqo
    Cmp(AsmType, AsmOperand, AsmOperand),
    Jmp(String),
    NonlocalJmp(String),
    JmpIndirect(AsmOperand),
    JmpCC(CondCode, String),
    SetCC(CondCode, AsmOperand),
    Label(String),
    LoadLabelAddress(String, AsmOperand),
    BuiltinSetjmp {
        buf: AsmOperand,
        dst: AsmOperand,
        label: String,
        end_label: String,
    },
    BuiltinLongjmp {
        buf: AsmOperand,
        value: AsmOperand,
    },
    Push(AsmOperand),
    Call(String, usize, usize, bool, bool), // name, int_reg_args, sse_reg_args, indirect, local
    /// Leave the function by jumping to another: name, indirect, local.
    TailCall(String, bool, bool),
    Pop(Reg),
    Cvtsi2sd(AsmType, AsmOperand, AsmOperand), // int/long -> double
    Cvtsi2ss(AsmType, AsmOperand, AsmOperand), // int/long -> float
    Cvttsd2si(AsmType, AsmOperand, AsmOperand), // double -> int/long (truncate)
    Cvttss2si(AsmType, AsmOperand, AsmOperand), // float -> int/long (truncate)
    Lea(AsmOperand, AsmOperand),               // Load effective address
    And(AsmType, AsmOperand, AsmOperand),      // bitwise and
    Or(AsmType, AsmOperand, AsmOperand),       // bitwise or
    Xor(AsmType, AsmOperand, AsmOperand),      // bitwise xor
    Test(AsmType, AsmOperand, AsmOperand),     // bitwise test
    Shl(AsmType, AsmOperand, AsmOperand),      // shift left
    Shr(AsmType, AsmOperand, AsmOperand),      // shift right
    Sar(AsmType, AsmOperand, AsmOperand),      // arithmetic shift right
    Ror(AsmType, AsmOperand, AsmOperand),      // rotate right
    Rol(AsmType, AsmOperand, AsmOperand),      // rotate left
    Cvtss2sd(AsmOperand, AsmOperand),          // float -> double
    Cvtsd2ss(AsmOperand, AsmOperand),          // double -> float
    X87Binary(AsmX87BinaryOp),
    Fld(AsmType, AsmOperand),     // Load x87 stack
    Fstp(AsmType, AsmOperand),    // Store and pop x87 stack
    Fisttp(AsmType, AsmOperand),  // Store x87 as integer and pop
    Fxch,                         // Exchange x87 top two registers
    FstpQ,                        // Store 80-bit and pop (x87 long double)
    FldQ(AsmOperand),             // Load 80-bit (x87 long double)
    X87Push(AsmType, AsmOperand), // Push to x87
    X87Pop(AsmType, AsmOperand),  // Pop from x87
    Unreachable,
    Ret,
    AllocateStack(i64),
    DeallocateStack(i64),
    LoadIndirect(AsmType, Reg, AsmOperand),
    StoreIndirect(AsmType, AsmOperand, Reg),
    CopyToStackArg {
        src_ptr: AsmOperand,
        dst_offset: i32,
        size: usize,
    },
    CopyFromStackArg {
        src_offset: i32,
        dst: AsmOperand,
        size: usize,
    },
    AArch64AddPtr(AsmOperand, AsmOperand, i64, AsmOperand),
    AArch64Extr(AsmOperand, AsmOperand, u8, AsmOperand),
    AArch64Umulh(AsmOperand, AsmOperand, AsmOperand),
    AArch64LoadAdjusted(AsmType, AsmOperand, Reg, i32),
    AArch64StoreOutgoingArg(AsmType, AsmOperand, i32, i32),
    AArch64Rem(AsmType, bool, AsmOperand, AsmOperand, AsmOperand),
    AArch64SaveLink {
        offset: i32,
        frame_pointer: bool,
    },
    AArch64RestoreLink(i32),
    AArch64AllocateLargeStack(i64),
    AArch64DeallocateLargeStack(i64),
    AArch64StoreLargeLocalBase {
        base_offset: i64,
        dst_offset: i32,
    },
    AArch64UIntToDouble(AsmType, AsmOperand, AsmOperand),
    AArch64UIntToFloat(AsmType, AsmOperand, AsmOperand),
    AArch64DoubleToUInt(AsmType, AsmOperand, AsmOperand),
    AArch64FloatToUInt(AsmType, AsmOperand, AsmOperand),
    AArch64FloatToDouble(AsmOperand, AsmOperand),
    AArch64DoubleToFloat(AsmOperand, AsmOperand),
    X86SetVarargsXmmCount(usize),
    AtomicFence,
    AtomicRmw(AsmType, AsmBinaryOp, bool, AsmOperand),
    AtomicExchange(AsmType, AsmOperand),
    AtomicCompareExchange(AsmType, AsmOperand),
    AtomicCompareSwap(AsmType, bool, AsmOperand),
    X87Load(AsmType, AsmOperand),
    X87LoadIndirect(AsmType, Reg),
    X87Store(AsmOperand),
    X87StoreFloat(AsmType, AsmOperand),
    X87StoreIndirect(Reg),
    X87StoreInt(AsmType, AsmOperand),
    X87UnaryNeg,
    X87Compare,
}

/// Collect named ELF sections and emit visibility directives before definitions.
pub fn emit_symbol_directives<'a>(
    file: &mut dyn std::io::Write,
    program: &'a AsmProgram,
    target: &crate::target::Target,
) -> std::io::Result<std::collections::HashMap<&'a str, String>> {
    use crate::target::TargetOs;
    let defined = defined_symbols(program);
    let mut sections = std::collections::HashMap::new();
    for item in &program.top_level {
        if let AsmTopLevel::StaticVar(sv) = item {
            if target.os == TargetOs::Linux {
                if let Some((SymbolAttribute::Section(section), name)) =
                    SymbolAttribute::from_marker(&sv.name)
                {
                    sections.insert(name, section);
                }
            }
            if let Some(directive) = symbol_marker_directive(&sv.name, &defined, target) {
                file.write_all(directive.as_bytes())?;
            }
        }
    }
    Ok(sections)
}

pub fn emit_elf_data_section(w: &mut dyn std::io::Write, section: &str) -> std::io::Result<()> {
    let flags = if section.split('.').any(|s| s == "rodata") {
        "a"
    } else {
        "aw"
    };
    let kind = if section == ".bss" || section.starts_with(".bss.") {
        "nobits"
    } else {
        "progbits"
    };
    writeln!(w, "\t.section {section},\"{flags}\",@{kind}")
}

/// Returns the assembler section directive for the marker objects the parser
/// synthesizes for GNU `constructor`/`destructor` functions.
pub fn init_function_section(name: &str, target: &crate::target::Target) -> Option<&'static str> {
    use crate::target::TargetOs;
    let destructor = if name.starts_with("__rnqcc_ctor_") {
        false
    } else if name.starts_with("__rnqcc_dtor_") {
        true
    } else {
        return None;
    };
    Some(match (target.os, destructor) {
        (TargetOs::Linux, false) => "\t.section .init_array,\"aw\",@init_array",
        (TargetOs::Linux, true) => "\t.section .fini_array,\"aw\",@fini_array",
        (TargetOs::MacOs, false) => "\t.section __DATA,__mod_init_func,mod_init_funcs",
        (TargetOs::MacOs, true) => "\t.section __DATA,__mod_term_func,mod_term_funcs",
    })
}

/// Names of symbols defined by this translation unit (functions, data, aliases),
/// excluding the synthetic marker objects.
pub fn defined_symbols(program: &crate::types::AsmProgram) -> std::collections::HashSet<String> {
    let mut defined = std::collections::HashSet::new();
    for item in &program.top_level {
        match item {
            crate::types::AsmTopLevel::Function(function) => {
                defined.insert(function.name.clone());
            }
            crate::types::AsmTopLevel::StaticVar(sv) if !sv.name.starts_with("__rnqcc_") => {
                defined.insert(sv.name.clone());
            }
            crate::types::AsmTopLevel::Alias { name, .. } => {
                defined.insert(name.clone());
            }
            _ => {}
        }
    }
    defined
}

/// The assembly text of a file-scope `asm(...)` marker static, if `sv` is one.
pub fn toplevel_asm_text(sv: &crate::types::AsmStaticVar) -> Option<String> {
    if !sv.name.starts_with("__rnqcc_toplevel_asm_") {
        return None;
    }
    let mut text = String::new();
    for init in &sv.init_values {
        if let crate::types::StaticInit::StringInit(s, _) = init {
            text.push_str(s);
        }
    }
    // Leave the assembler in the text section, as GCC assumes.
    Some(format!("\t.text\n{text}\n"))
}

/// The assembler directive a symbol marker stands for, if `name` is a marker
/// that needs one on this target.
pub fn symbol_marker_directive(
    name: &str,
    defined: &HashSet<String>,
    target: &crate::target::Target,
) -> Option<String> {
    use crate::target::TargetOs;
    let (attribute, symbol) = SymbolAttribute::from_marker(name)?;
    let label = target.show_symbol(symbol);
    let directive = match (attribute, target.os, defined.contains(symbol)) {
        (SymbolAttribute::Visibility(v), TargetOs::Linux, _) => {
            if v == crate::types::ElfVisibility::Default {
                return None;
            }
            return Some(format!("\t.{} {label}\n", v.name()));
        }
        (SymbolAttribute::Visibility(_), TargetOs::MacOs, _) => return None,
        (SymbolAttribute::Weak, TargetOs::Linux, _) => ".weak",
        (SymbolAttribute::Weak, TargetOs::MacOs, true) => ".weak_definition",
        (SymbolAttribute::Weak, TargetOs::MacOs, false) => ".weak_reference",
        (SymbolAttribute::Used, TargetOs::MacOs, true) => ".no_dead_strip",
        // ELF linkers only discard whole sections, and `used` does not promise
        // to survive that.
        (
            SymbolAttribute::Error
            | SymbolAttribute::Used
            | SymbolAttribute::Section(_)
            | SymbolAttribute::NoInline,
            ..,
        ) => return None,
    };
    Some(format!("\t{directive} {label}\n"))
}

/// Symbols that are declared with `.weak` on ELF. They must not be `.globl`
/// too: assemblers disagree about which of the two directives wins.
pub fn elf_weak_symbols(program: &AsmProgram, target: &crate::target::Target) -> HashSet<String> {
    let markers = program.top_level.iter().filter_map(|item| match item {
        AsmTopLevel::StaticVar(sv) => SymbolAttribute::from_marker(&sv.name),
        _ => None,
    });
    markers
        .filter(|(attribute, _)| {
            *attribute == SymbolAttribute::Weak && target.os == crate::target::TargetOs::Linux
        })
        .map(|(_, symbol)| symbol.to_string())
        .collect()
}

/// Next number substituted for `%=` in an inline asm template.
pub fn next_inline_asm_id() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// One piece of an inline asm template.
#[derive(Debug, PartialEq)]
pub enum TemplatePiece<'a> {
    Text(&'a str),
    /// `%[modifier]N` or `%[modifier][name]`.
    Operand {
        modifier: Option<char>,
        index: usize,
    },
    UniqueId,
}

/// Split an extended-asm template into text and operand references. `%%`
/// becomes `%`; `{a|b}` dialect alternatives pick the first (AT&T) form.
pub fn parse_inline_asm_template<'a>(
    template: &'a str,
    names: &[Option<String>],
) -> Result<Vec<TemplatePiece<'a>>, String> {
    let bytes = template.as_bytes();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut dialect_depth = 0usize;
    let mut skipping_alternative = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if dialect_depth > 0 && (byte == b'|' || byte == b'}') {
            if !skipping_alternative && start < i {
                pieces.push(TemplatePiece::Text(&template[start..i]));
            }
            if byte == b'|' {
                skipping_alternative = true;
            } else {
                dialect_depth -= 1;
                skipping_alternative = false;
            }
            i += 1;
            start = i;
            continue;
        }
        if byte == b'{' && dialect_depth == 0 && template[i + 1..].contains('|') {
            if start < i {
                pieces.push(TemplatePiece::Text(&template[start..i]));
            }
            dialect_depth = 1;
            i += 1;
            start = i;
            continue;
        }
        if byte != b'%' || skipping_alternative {
            i += 1;
            continue;
        }
        if start < i {
            pieces.push(TemplatePiece::Text(&template[start..i]));
        }
        let Some(&next) = bytes.get(i + 1) else {
            return Err("inline asm template ends with '%'".to_string());
        };
        match next {
            b'%' => {
                pieces.push(TemplatePiece::Text("%"));
                i += 2;
            }
            b'=' => {
                pieces.push(TemplatePiece::UniqueId);
                i += 2;
            }
            b'{' | b'|' | b'}' => {
                pieces.push(TemplatePiece::Text(&template[i + 1..i + 2]));
                i += 2;
            }
            _ => {
                let mut j = i + 1;
                let mut modifier = None;
                if bytes[j].is_ascii_alphabetic() {
                    modifier = Some(bytes[j] as char);
                    j += 1;
                }
                let index = if bytes.get(j) == Some(&b'[') {
                    let close = template[j..]
                        .find(']')
                        .map(|offset| j + offset)
                        .ok_or_else(|| "unterminated %[name] in inline asm".to_string())?;
                    let name = &template[j + 1..close];
                    j = close + 1;
                    names
                        .iter()
                        .position(|candidate| candidate.as_deref() == Some(name))
                        .ok_or_else(|| format!("unknown inline asm operand name [{name}]"))?
                } else {
                    let digits_start = j;
                    while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                        j += 1;
                    }
                    if digits_start == j {
                        return Err(format!(
                            "invalid inline asm operand reference '%{}'",
                            &template[i + 1..j.max(i + 2).min(template.len())]
                        ));
                    }
                    template[digits_start..j]
                        .parse()
                        .map_err(|_| "invalid inline asm operand number".to_string())?
                };
                if index >= names.len() {
                    return Err(format!("inline asm operand number {index} out of range"));
                }
                pieces.push(TemplatePiece::Operand { modifier, index });
                i = j;
            }
        }
        start = i;
    }
    if start < bytes.len() && !skipping_alternative {
        pieces.push(TemplatePiece::Text(&template[start..]));
    }
    Ok(pieces)
}

/// How a backend treats a register named in an inline asm clobber list.
pub enum ClobberedRegister {
    /// A register the operand allocator could pick: keep operands off it.
    Gp(Reg),
    Xmm(XmmReg),
    /// A callee-saved register (assembler name) to save around the template.
    Saved(String),
    /// Caller-saved but never allocated, or not a register at all.
    Ignore,
}

/// Target description for [`lower_inline_asm`].
pub struct InlineAsmTarget<'a> {
    pub gp_pool: &'a [Reg],
    pub fp_pool: &'a [XmmReg],
    pub is_x86: bool,
    pub clobber: &'a dyn Fn(&str) -> Result<ClobberedRegister, String>,
}

/// Lower a TACKY inline asm statement: move inputs and memory addresses into
/// distinct caller-saved registers, run the template, and copy outputs back.
/// The register allocator treats the asm like a call, so no allocated value
/// lives in a caller-saved register across it.
pub fn lower_inline_asm(
    asm: &crate::types::TackyInlineAsm,
    target: &InlineAsmTarget<'_>,
    operand_of: &mut dyn FnMut(&crate::types::TackyVal) -> Result<AsmOperand, String>,
    type_of: &mut dyn FnMut(&crate::types::TackyVal) -> Result<AsmType, String>,
    out: &mut Vec<AsmInstr>,
) -> Result<(), String> {
    use crate::types::{TackyAsmOperandKind, TackyVal};
    let mut gp_free: Vec<Reg> = target.gp_pool.to_vec();
    // AArch64 x8 is normally reserved for indirect results. Only admit it
    // when a fixed register operand explicitly requests it.
    if !target.is_x86
        && asm.operands.iter().any(|operand| {
            matches!(
                operand.kind,
                TackyAsmOperandKind::Reg {
                    specific: Some('8')
                }
            )
        })
    {
        gp_free.push(Reg::BX);
    }
    let mut fp_free: Vec<XmmReg> = target.fp_pool.to_vec();
    let mut saved_clobbers: Vec<String> = Vec::new();
    let mut writes = Vec::new();
    for clobber in &asm.clobbers {
        let name = clobber.trim().trim_start_matches('%');
        if matches!(name, "memory" | "cc" | "dirflag" | "fpsr" | "flags" | "") {
            continue;
        }
        match (target.clobber)(name)? {
            ClobberedRegister::Gp(reg) => {
                gp_free.retain(|free| *free != reg);
                writes.push(AsmOperand::Reg(reg));
            }
            ClobberedRegister::Xmm(reg) => {
                fp_free.retain(|free| *free != reg);
                writes.push(AsmOperand::Xmm(reg));
            }
            ClobberedRegister::Saved(name) => {
                if target.is_x86 {
                    gp_free.retain(|reg| {
                        !matches!(
                            (reg, name.as_str()),
                            (Reg::R12, "r12")
                                | (Reg::R13, "r13")
                                | (Reg::R14, "r14")
                                | (Reg::R15, "r15")
                        )
                    });
                }
                if !saved_clobbers.contains(&name) {
                    saved_clobbers.push(name);
                }
            }
            ClobberedRegister::Ignore => {}
        }
    }

    let count = asm.operands.len();
    let mut args: Vec<Option<InlineAsmArg>> = vec![None; count];
    let mut types: Vec<Option<AsmType>> = vec![None; count];
    for (index, operand) in asm.operands.iter().enumerate() {
        if matches!(
            operand.kind,
            TackyAsmOperandKind::Reg { .. } | TackyAsmOperandKind::Fp
        ) {
            let ty = type_of(&operand.val)?;
            if matches!(ty, AsmType::LongDouble | AsmType::Vector256)
                && operand.kind == TackyAsmOperandKind::Fp
            {
                types[index] = Some(ty);
                continue;
            }
            if ty == AsmType::Octword || ty == AsmType::LongDouble {
                return Err("inline asm operands wider than 64 bits are not supported".to_string());
            }
            let is_float = matches!(ty, AsmType::Float | AsmType::Double);
            match operand.kind {
                // An integer in an FP/SIMD register (AArch64 `w` for `pmull`):
                // move its bits as a same-width floating value.
                TackyAsmOperandKind::Fp if !is_float => {
                    types[index] = Some(match ty {
                        AsmType::Quadword => AsmType::Double,
                        AsmType::Longword => AsmType::Float,
                        AsmType::Word | AsmType::Byte if !target.is_x86 => ty,
                        _ => {
                            return Err("inline asm FP register operand must be 32 or 64 bits wide"
                                .to_string())
                        }
                    });
                    continue;
                }
                TackyAsmOperandKind::Reg { .. } if is_float => {
                    return Err(
                        "inline asm general register operand cannot hold a floating value"
                            .to_string(),
                    )
                }
                _ => {}
            }
            types[index] = Some(ty);
        }
    }

    let take_gp = |free: &mut Vec<Reg>| -> Result<Reg, String> {
        if free.is_empty() {
            return Err("inline asm needs more registers than are available".to_string());
        }
        Ok(free.remove(0))
    };
    let specific_reg = |letter: char| -> Option<Reg> {
        if !target.is_x86 {
            return match (target.clobber)(&format!("x{letter}")).ok()? {
                ClobberedRegister::Gp(reg) => Some(reg),
                _ => None,
            };
        }
        Some(match letter {
            'a' => Reg::AX,
            'c' => Reg::CX,
            'd' => Reg::DX,
            'S' => Reg::SI,
            'D' => Reg::DI,
            _ => return None,
        })
    };
    // Reserve fixed operands before choosing general registers, including
    // the scratch register used to preserve RBX for a b constraint.
    let names: Vec<_> = asm
        .operands
        .iter()
        .map(|operand| operand.name.clone())
        .collect();
    let mut fixed_owners: Vec<(Reg, bool, bool)> = Vec::new();
    for pass_specific in [true, false] {
        // Only legacy registers have a high byte. Reserve them after fixed
        // operands and clobbers, before unconstrained inputs and addresses.
        // A low byte used alongside %h must also avoid a REX prefix.
        if !pass_specific && target.is_x86 && !asm.basic && asm.template.contains("%h") {
            let pieces = parse_inline_asm_template(&asm.template, &names)?;
            for byte in ['h', 'b'] {
                for piece in &pieces {
                    let TemplatePiece::Operand {
                        modifier: Some(m),
                        index,
                    } = *piece
                    else {
                        continue;
                    };
                    if m != byte {
                        continue;
                    }
                    let i = asm.operands[index].tied_to.unwrap_or(index);
                    if args[i].is_some()
                        || !matches!(
                            asm.operands[i].kind,
                            TackyAsmOperandKind::Reg { specific: None }
                        )
                    {
                        continue;
                    }
                    if let Some(pos) = gp_free
                        .iter()
                        .position(|r| matches!(r, Reg::AX | Reg::CX | Reg::DX))
                    {
                        args[i] = Some(InlineAsmArg::Reg(
                            gp_free.remove(pos),
                            types[i].unwrap_or(AsmType::Quadword),
                        ));
                    }
                }
            }
        }
        for (index, operand) in asm.operands.iter().enumerate() {
            if args[index].is_some() || operand.tied_to.is_some() {
                continue;
            }
            let output = index < asm.num_outputs;
            let arg = match operand.kind {
                TackyAsmOperandKind::Reg {
                    specific: Some(letter),
                } if pass_specific == (letter != 'b') => {
                    let ty = types[index].unwrap_or(AsmType::Quadword);
                    if letter == 'b' {
                        InlineAsmArg::X86Rbx {
                            scratch: take_gp(&mut gp_free)?,
                            ty,
                            input: !output,
                            output,
                        }
                    } else {
                        let reg = specific_reg(letter).ok_or_else(|| {
                            format!("unsupported inline asm register constraint '{letter}'")
                        })?;
                        if gp_free.contains(&reg) {
                            gp_free.retain(|free| *free != reg);
                            fixed_owners.push((reg, output, operand.early_clobber));
                        } else {
                            // An input may share a fixed register with an output
                            // that is not early-clobber (it is read first).
                            let shareable = !output
                                && fixed_owners.iter().any(|(owner, owner_output, early)| {
                                    *owner == reg && *owner_output && !*early
                                })
                                && !fixed_owners.iter().any(|(owner, owner_output, _)| {
                                    *owner == reg && !*owner_output
                                });
                            if !shareable {
                                return Err(format!(
                                    "inline asm register constraint '{letter}' conflicts with another operand or clobber"
                                ));
                            }
                            fixed_owners.push((reg, output, false));
                        }
                        InlineAsmArg::Reg(reg, ty)
                    }
                }
                TackyAsmOperandKind::Reg { specific: None } if !pass_specific => {
                    // Without early clobber, inputs are consumed before the
                    // output is written. Reuse an available fixed output of
                    // the same width, respecting explicit and implicit ties.
                    let mut shared = None;
                    if target.is_x86 && !output {
                        for (i, arg) in args.iter().take(asm.num_outputs).enumerate() {
                            let Some(InlineAsmArg::Reg(reg, _)) = arg else {
                                continue;
                            };
                            if !matches!(asm.operands[i].kind, TackyAsmOperandKind::Reg { specific: Some(_) })
                                || types[i] != types[index]
                                || asm.operands[i].early_clobber
                                || asm.operands.iter().any(|op| op.tied_to == Some(i))
                                || args[asm.num_outputs..].iter().any(|arg| {
                                    matches!(arg, Some(InlineAsmArg::Reg(used, _)) if used == reg)
                                })
                            {
                                continue;
                            }
                            shared = Some(*reg);
                            break;
                        }
                    }
                    let reg = match shared {
                        Some(reg) => reg,
                        None => take_gp(&mut gp_free)?,
                    };
                    InlineAsmArg::Reg(reg, types[index].unwrap_or(AsmType::Quadword))
                }
                TackyAsmOperandKind::Fp if !pass_specific => {
                    if fp_free.is_empty() {
                        return Err(
                            "inline asm needs more FP registers than are available".to_string()
                        );
                    }
                    InlineAsmArg::Xmm(fp_free.remove(0), types[index].unwrap_or(AsmType::Double))
                }
                TackyAsmOperandKind::Mem if !pass_specific => {
                    InlineAsmArg::Mem(take_gp(&mut gp_free)?)
                }
                TackyAsmOperandKind::StackPointer if !pass_specific => InlineAsmArg::StackPointer,
                TackyAsmOperandKind::Symbol(offset) if !pass_specific => {
                    let TackyVal::Var(name) = &operand.val else {
                        return Err("inline asm symbol operand lost its symbol".to_owned());
                    };
                    InlineAsmArg::Symbol(name.clone(), offset)
                }
                TackyAsmOperandKind::Imm | TackyAsmOperandKind::Relocatable if !pass_specific => {
                    match &operand.val {
                        TackyVal::Constant(value) => InlineAsmArg::Imm(*value),
                        _ => {
                            return Err("inline asm immediate operand is not a constant".to_string())
                        }
                    }
                }
                _ => continue,
            };
            args[index] = Some(arg);
        }
    }
    // Tied inputs share their output's register.
    for (index, operand) in asm.operands.iter().enumerate() {
        if let Some(target_index) = operand.tied_to {
            let Some(tied) = args.get_mut(target_index).and_then(Option::as_mut) else {
                return Err("inline asm matching constraint names an invalid operand".to_string());
            };
            if let InlineAsmArg::X86Rbx { input, .. } = tied {
                *input = true;
            }
            if matches!(
                tied,
                InlineAsmArg::Mem(_) | InlineAsmArg::Imm(_) | InlineAsmArg::Symbol(..)
            ) {
                return Err(
                    "inline asm matching constraint must name a register output".to_string()
                );
            }
            args[index] = Some(args[target_index].clone().expect("tied output assigned"));
        }
    }
    let args: Vec<InlineAsmArg> = args
        .into_iter()
        .map(|arg| arg.ok_or_else(|| "inline asm operand left unassigned".to_string()))
        .collect::<Result<_, _>>()?;

    let reg_operand = |arg: &InlineAsmArg| -> Option<AsmOperand> {
        match arg {
            InlineAsmArg::Reg(reg, _) | InlineAsmArg::Mem(reg) => Some(AsmOperand::Reg(*reg)),
            InlineAsmArg::X86Rbx { scratch, .. } => Some(AsmOperand::Reg(*scratch)),
            InlineAsmArg::Xmm(reg, _) => Some(AsmOperand::Xmm(*reg)),
            InlineAsmArg::Imm(_)
            | InlineAsmArg::Text(_)
            | InlineAsmArg::Symbol(..)
            | InlineAsmArg::StackPointer => None,
        }
    };
    let mut reads = Vec::new();
    for (index, operand) in asm.operands.iter().enumerate() {
        let output = index < asm.num_outputs;
        let arg = &args[index];
        let Some(reg) = reg_operand(arg) else {
            continue;
        };
        match (output, arg) {
            (_, InlineAsmArg::Mem(_)) => {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    operand_of(&operand.val)?,
                    reg.clone(),
                ));
                reads.push(reg);
            }
            (false, _) => {
                let ty = types[index].unwrap_or(AsmType::Quadword);
                out.push(AsmInstr::Mov(ty, operand_of(&operand.val)?, reg.clone()));
                reads.push(reg);
            }
            (true, _) => writes.push(reg),
        }
    }
    out.push(AsmInstr::InlineAsm(Box::new(InlineAsmInstr {
        precise_clobbers: asm.precise_clobbers,
        template: asm.template.clone(),
        args: args.clone(),
        names,
        reads,
        writes,
        saved_clobbers,
        basic: asm.basic,
    })));
    for (index, operand) in asm.operands.iter().enumerate().take(asm.num_outputs) {
        if matches!(args[index], InlineAsmArg::Mem(_)) {
            continue;
        }
        let ty = types[index].unwrap_or(AsmType::Quadword);
        if let Some(reg) = reg_operand(&args[index]) {
            out.push(AsmInstr::Mov(ty, reg, operand_of(&operand.val)?));
        }
    }
    let _ = target.is_x86;
    Ok(())
}

// Linux binary128 helpers return a signed comparison against zero.
pub(super) fn long_double_helper(op: &TackyBinaryOp) -> Option<&'static str> {
    match op {
        TackyBinaryOp::Add => Some("__addtf3"),
        TackyBinaryOp::Sub => Some("__subtf3"),
        TackyBinaryOp::Mul => Some("__multf3"),
        TackyBinaryOp::Div => Some("__divtf3"),
        _ => None,
    }
}

pub(super) struct LongDoubleComparison {
    pub helper: &'static str,
    pub condition: CondCode,
}

pub(super) fn long_double_comparison_helper(op: &TackyBinaryOp) -> Option<LongDoubleComparison> {
    match op {
        TackyBinaryOp::Equal => Some(LongDoubleComparison {
            helper: "__eqtf2",
            condition: CondCode::E,
        }),
        TackyBinaryOp::NotEqual => Some(LongDoubleComparison {
            helper: "__netf2",
            condition: CondCode::NE,
        }),
        TackyBinaryOp::LessThan => Some(LongDoubleComparison {
            helper: "__lttf2",
            condition: CondCode::L,
        }),
        TackyBinaryOp::LessEqual => Some(LongDoubleComparison {
            helper: "__letf2",
            condition: CondCode::LE,
        }),
        TackyBinaryOp::GreaterThan => Some(LongDoubleComparison {
            helper: "__gttf2",
            condition: CondCode::G,
        }),
        TackyBinaryOp::GreaterEqual => Some(LongDoubleComparison {
            helper: "__getf2",
            condition: CondCode::GE,
        }),
        _ => None,
    }
}

/// Live intervals (first and last instruction index) of compiler temporaries
/// that are defined and fully consumed inside one basic block, so their stack
/// slots can be shared with other temporaries whose intervals do not overlap.
pub(super) fn shareable_temp_intervals(
    function: &TackyFunction,
    types: &IndexMap<String, CType>,
    array_sizes: &IndexMap<String, usize>,
    var_struct_tags: &HashMap<String, String>,
    global_vars: &HashSet<String>,
) -> HashMap<String, (usize, usize)> {
    use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};

    #[derive(Clone, Copy)]
    struct Span {
        first: usize,
        last: usize,
        block: usize,
        valid: bool,
    }

    let aliased = AliasedVars::new(&function.body, global_vars);
    let mut spans: HashMap<String, Span> = HashMap::new();
    let mut block = 0usize;
    for (index, instr) in function.body.iter().enumerate() {
        match instr {
            TackyInstr::Label(_) | TackyInstr::BuiltinSetjmp { .. } => block += 1,
            _ => {}
        }
        let mut events: Vec<(String, bool)> = Vec::new();
        for_each_instr_source_var(instr, |name| events.push((name.to_string(), false)));
        for_each_instr_defined_var(instr, |name| events.push((name.to_string(), true)));
        for (name, is_def) in events {
            if !name.starts_with("__rnqcc_tmp.") {
                continue;
            }
            spans
                .entry(name)
                .and_modify(|span| {
                    span.last = index;
                    if span.block != block {
                        span.valid = false;
                    }
                })
                .or_insert(Span {
                    first: index,
                    last: index,
                    block,
                    // The value must be produced before it is read.
                    valid: is_def,
                });
        }
        if matches!(
            instr,
            TackyInstr::Jump(_)
                | TackyInstr::NonlocalJump(_)
                | TackyInstr::JumpIfZero(..)
                | TackyInstr::JumpIfNotZero(..)
                | TackyInstr::JumpIndirect(_)
                | TackyInstr::Return(_)
                | TackyInstr::BuiltinLongjmp { .. }
                | TackyInstr::BuiltinSetjmp { .. }
                | TackyInstr::Unreachable
        ) {
            block += 1;
        }
    }
    spans
        .into_iter()
        .filter(|(name, span)| {
            span.valid
                && !aliased.contains(name)
                && !global_vars.contains(name)
                && !array_sizes.contains_key(name)
                && !var_struct_tags.contains_key(name)
                && matches!(
                    types.get(name).copied().unwrap_or(CType::Int),
                    CType::Char
                        | CType::SChar
                        | CType::UnsignedPlainChar
                        | CType::UChar
                        | CType::Bool
                        | CType::Short
                        | CType::UShort
                        | CType::Int
                        | CType::UInt
                        | CType::Long
                        | CType::ULong
                        | CType::Pointer
                        | CType::Float
                        | CType::Double
                )
        })
        .map(|(name, span)| (name, (span.first, span.last)))
        .collect()
}

#[cfg(test)]
mod inline_asm_template_tests {
    use super::*;

    #[test]
    fn parses_operands_modifiers_names_and_escapes() {
        let names = vec![None, Some("acc".to_string())];
        let pieces = parse_inline_asm_template("add %w0, %[acc], #1 // 100%% %=", &names).unwrap();
        assert_eq!(
            pieces,
            vec![
                TemplatePiece::Text("add "),
                TemplatePiece::Operand {
                    modifier: Some('w'),
                    index: 0
                },
                TemplatePiece::Text(", "),
                TemplatePiece::Operand {
                    modifier: None,
                    index: 1
                },
                TemplatePiece::Text(", #1 // 100"),
                TemplatePiece::Text("%"),
                TemplatePiece::Text(" "),
                TemplatePiece::UniqueId,
            ]
        );
    }

    #[test]
    fn picks_first_dialect_alternative() {
        let names = vec![None];
        let pieces = parse_inline_asm_template("{movl %0, %%eax|mov eax, %0}", &names).unwrap();
        assert_eq!(
            pieces,
            vec![
                TemplatePiece::Text("movl "),
                TemplatePiece::Operand {
                    modifier: None,
                    index: 0
                },
                TemplatePiece::Text(", "),
                TemplatePiece::Text("%"),
                TemplatePiece::Text("eax"),
            ]
        );
    }

    #[test]
    fn rejects_out_of_range_operand() {
        assert!(parse_inline_asm_template("mov %3, %0", &[None]).is_err());
    }
}
