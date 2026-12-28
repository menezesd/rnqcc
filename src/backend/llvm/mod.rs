//! Lower rnqcc's typed three-address code to LLVM IR. LLVM is only loaded for
//! target instruction selection, register allocation and integrated assembly.
//! Parsing, C layout, ABI classification and TACKY optimisation stay in rnqcc.
mod debug;
mod function;
mod inline_asm;
mod instructions;
mod library;

use crate::compile::CompatibilityOptions;
use crate::types::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::CStr;
use std::fmt::Write;

pub struct Machine {
    target: Target,
    family: &'static str,
    triple: &'static CStr,
    cpu: &'static CStr,
    features: &'static CStr,
    abi: &'static CStr,
    options: CompatibilityOptions,
}

impl Machine {
    pub fn new(target: Target, options: CompatibilityOptions) -> Result<Self, String> {
        let (family, triple, cpu, features, abi) = match target.arch {
            Arch::I386 | Arch::Code16 => (
                "X86",
                if target.arch == Arch::I386 {
                    c"i386-unknown-linux-gnu"
                } else {
                    c"i386-unknown-linux-code16"
                },
                c"i386",
                c"+x87,-sse,-sse2,-mmx",
                c"",
            ),
            Arch::Riscv64 => {
                let (features, abi) = if options.general_regs_only {
                    (c"+m,+a,+c,+zicsr,+zifencei,+zihintpause", c"lp64")
                } else {
                    (c"+m,+a,+f,+d,+c,+zicsr,+zifencei,+zihintpause", c"lp64d")
                };
                (
                    "RISCV",
                    c"riscv64-unknown-linux-gnu",
                    c"generic-rv64",
                    features,
                    abi,
                )
            }
            Arch::X86_64 => ("X86", c"x86_64-unknown-linux-gnu", c"x86-64", c"", c""),
            Arch::AArch64 => (
                "AArch64",
                c"aarch64-unknown-linux-gnu",
                c"generic",
                // Generic LLVM codegen omits some base A64 system
                // registers unless the architecture is selected explicitly.
                c"+v8a",
                c"",
            ),
        };
        if target.os != TargetOs::Linux {
            return Err("integrated ELF output requires a Linux target".into());
        }
        Ok(Self {
            target,
            family,
            triple,
            cpu,
            features,
            abi,
            options,
        })
    }

    pub fn emit(&self, ir: &str, object: bool, optimize: bool) -> Result<Vec<u8>, String> {
        library::emit(self, ir, object, optimize)
    }

    pub fn assemble(&self, text: &[u8]) -> Result<Vec<u8>, String> {
        self.assemble_for(text, None)
    }

    pub fn assemble_for(&self, text: &[u8], arch: Option<&str>) -> Result<Vec<u8>, String> {
        let prefix = if let Some(arch) = arch {
            if self.target.arch != Arch::AArch64
                || arch.is_empty()
                || !arch
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+' | b'_'))
            {
                return Err(format!("invalid AArch64 assembler architecture {arch:?}"));
            }
            format!(".arch {arch}\n")
        } else {
            String::new()
        };
        self.emit(
            &format!(
                "target triple = \"{}\"\nmodule asm \"{}{}\"\n",
                self.triple.to_string_lossy(),
                escape(prefix.as_bytes()),
                escape(text)
            ),
            true,
            false,
        )
    }

    pub fn lower(&self, program: &TackyProgram) -> Result<String, String> {
        Module::new(self, program).generate()
    }

    pub(crate) fn lower_with_debug(
        &self,
        program: &TackyProgram,
        files: &indexmap::IndexSet<String>,
        optimized: bool,
    ) -> Result<String, String> {
        let mut module = Module::new(self, program);
        if !files.is_empty() {
            module.debug = Some(debug::Metadata::new(files, optimized));
        }
        module.generate()
    }
}

fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'"' | b'\\' => write!(out, "\\{b:02X}").unwrap(),
            32..=126 => out.push(b as char),
            _ => write!(out, "\\{b:02X}").unwrap(),
        }
    }
    out
}

fn symbol(name: &str) -> String {
    match crate::target::asm_label(name) {
        // LLVM leaves names that start with this byte unprefixed.
        Some(label) => format!("@\"\\01{}\"", escape(label.as_bytes())),
        None => format!("@\"{}\"", escape(name.as_bytes())),
    }
}

fn ty(c: CType) -> &'static str {
    match c {
        CType::Void => "void",
        CType::Float => "float",
        CType::Double => "double",
        CType::LongDouble if pointer_size() == 4 => "x86_fp80",
        CType::LongDouble => "fp128",
        CType::Struct => "i64",
        _ => match c.size() {
            1 => "i8",
            2 => "i16",
            4 => "i32",
            8 => "i64",
            16 => "i128",
            _ => unreachable!(),
        },
    }
}

fn fp_constant(v: f64, ct: CType) -> String {
    let v = if ct == CType::Float {
        v as f32 as f64
    } else {
        v
    };
    let hex = format!("0x{:016X}", v.to_bits());
    if ct == CType::LongDouble {
        format!("fpext (double {hex} to {})", ty(ct))
    } else {
        hex
    }
}

struct Module<'a> {
    machine: &'a Machine,
    program: &'a TackyProgram,
    definitions: HashSet<&'a str>,
    externals: BTreeMap<String, bool>, // true for calls
    visibility: HashMap<&'a str, ElfVisibility>,
    weak: HashSet<&'a str>,
    noinline: HashSet<&'a str>,
    sections: HashMap<&'a str, String>,
    debug: Option<debug::Metadata>,
    used: BTreeSet<&'a str>,
}

impl<'a> Module<'a> {
    fn new(machine: &'a Machine, program: &'a TackyProgram) -> Self {
        let mut m = Self {
            machine,
            program,
            definitions: HashSet::new(),
            externals: BTreeMap::new(),
            visibility: HashMap::new(),
            weak: HashSet::new(),
            noinline: HashSet::new(),
            sections: HashMap::new(),
            used: BTreeSet::new(),
            debug: None,
        };
        for item in &program.top_level {
            let name = match item {
                TackyTopLevel::Function(f) => &f.name,
                TackyTopLevel::StaticConstant(c) => &c.name,
                TackyTopLevel::Alias { name, .. } => name,
                TackyTopLevel::StaticVar(v) => {
                    if let Some((attr, name)) = SymbolAttribute::from_marker(&v.name) {
                        match attr {
                            SymbolAttribute::Visibility(v) => {
                                m.visibility.insert(name, v);
                            }
                            SymbolAttribute::Weak => {
                                m.weak.insert(name);
                            }
                            SymbolAttribute::Section(s) => {
                                // A placed object may be referenced by linker scripts,
                                // assembly or a section with a shorter lifetime.
                                m.used.insert(name);
                                m.sections.insert(name, s);
                            }
                            SymbolAttribute::Used => {
                                m.used.insert(name);
                            }
                            SymbolAttribute::NoInline => {
                                m.noinline.insert(name);
                            }
                            SymbolAttribute::Error => {}
                        }
                        continue;
                    }
                    &v.name
                }
            };
            m.definitions.insert(name);
        }
        m
    }

    fn visibility(v: Option<&ElfVisibility>) -> &'static str {
        match v {
            Some(ElfVisibility::Hidden | ElfVisibility::Internal) => "hidden ",
            Some(ElfVisibility::Protected) => "protected ",
            _ => "",
        }
    }

    fn linkage(&self, name: &str, global: bool) -> String {
        if !global && !self.weak.contains(name) {
            return "internal ".into();
        }
        let weak = if self.weak.contains(name) {
            "weak "
        } else {
            ""
        };
        format!("{weak}{}", Self::visibility(self.visibility.get(name)))
    }
    fn section(&self, name: &str, comma: &str) -> String {
        self.sections
            .get(name)
            .map(|s| format!("{comma} section \"{}\"", escape(s.as_bytes())))
            .unwrap_or_default()
    }

    fn reference(&mut self, name: &str, call: bool) -> String {
        if !self.definitions.contains(name) {
            *self.externals.entry(name.into()).or_default() |= call;
        }
        symbol(name)
    }

    fn pointer(&mut self, name: &str, offset: i64) -> String {
        let (base, offset) = match split_data_offset(name) {
            Some(s) => (s.base, offset.wrapping_add(s.offset)),
            None => (name, offset),
        };
        let name = self.reference(base, false);
        if offset == 0 {
            name
        } else {
            format!("getelementptr (i8, ptr {name}, i64 {offset})")
        }
    }

    fn init(&mut self, init: &StaticInit) -> (String, String) {
        use StaticInit::*;
        let width = init.byte_size();
        let integer = format!("i{}", width * 8);
        match init {
            IntInit(v) => (integer, v.to_string()),
            LongInit(v) => (integer, v.to_string()),
            Int128Init(v) => (integer, v.to_string()),
            UIntInit(v) => (integer, v.to_string()),
            ULongInit(v) => (integer, v.to_string()),
            UInt128Init(v) => (integer, v.to_string()),
            ShortInit(v) => (integer, v.to_string()),
            UShortInit(v) => (integer, v.to_string()),
            CharInit(v) => (integer, v.to_string()),
            UCharInit(v) => (integer, v.to_string()),
            DoubleInit(v) => (integer, v.to_bits().to_string()),
            FloatInit(v) => (integer, v.to_bits().to_string()),
            LongDoubleInit(v) if pointer_size() == 4 => (integer, v.x87_bits().to_string()),
            LongDoubleInit(v) => (integer, v.quad_bits().to_string()),
            ZeroInit(_) => (format!("[{width} x i8]"), "zeroinitializer".into()),
            StringInit(s, nul) => {
                let mut bytes = c_string_bytes(s);
                if *nul {
                    bytes.push(0);
                }
                (
                    format!("[{width} x i8]"),
                    format!("c\"{}\"", escape(&bytes)),
                )
            }
            PointerInit(s) => ("ptr".into(), self.pointer(s, 0)),
            PointerInitOffset(s, n) => ("ptr".into(), self.pointer(s, *n)),
            LabelDiffInit(a, b, _) => {
                let a = self.pointer(a, 0);
                let b = self.pointer(b, 0);
                let value=format!("sub ({integer} ptrtoint (ptr {a} to {integer}), {integer} ptrtoint (ptr {b} to {integer}))");
                (integer, value)
            }
        }
    }

    fn generate(mut self) -> Result<String, String> {
        let mut ir = format!(
            "target triple = \"{}\"\n",
            self.machine.triple.to_string_lossy()
        );
        ir.push_str(
            "declare void @llvm.memcpy.inline.p0.p0.i64(ptr, ptr, i64 immarg, i1 immarg)\ndeclare void @llvm.va_start.p0(ptr)\ndeclare ptr @llvm.frameaddress.p0(i32 immarg)\n",
        );
        for item in &self.program.top_level {
            match item {
                TackyTopLevel::Function(f) => {
                    ir.push_str(
                        &function::Function::generate(&mut self, f)
                            .map_err(|e| format!("in function {}: {e}", f.name))?,
                    );
                }
                TackyTopLevel::StaticVar(v) => {
                    if SymbolAttribute::from_marker(&v.name).is_some() {
                        continue;
                    }
                    if v.name.starts_with("__rnqcc_toplevel_asm_") {
                        // Function aliases are emitted as file-scope .set
                        // directives. A weak .set needs an explicit binding.
                        if let Some(alias) = v.name.strip_prefix("__rnqcc_toplevel_asm_alias_") {
                            if self.weak.contains(alias) {
                                let name = self.machine.target.show_symbol(alias);
                                writeln!(ir, "module asm \".weak {}\"", escape(name.as_bytes()))
                                    .unwrap();
                            }
                        }
                        for init in &v.init_values {
                            if let StaticInit::StringInit(t, _) = init {
                                writeln!(ir, "module asm \"{}\"", escape(&c_string_bytes(t)))
                                    .unwrap();
                            }
                        }
                        continue;
                    }
                    let parts: Vec<_> = v.init_values.iter().map(|i| self.init(i)).collect();
                    let types = parts
                        .iter()
                        .map(|(t, _)| t.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let values = parts
                        .iter()
                        .map(|(t, v)| format!("{t} {v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    // Do not fold a pointer in a designated section into
                    // accesses to its initializer from an unrelated section.
                    let external = if self.sections.contains_key(v.name.as_str()) {
                        "externally_initialized "
                    } else {
                        ""
                    };
                    let storage = if self
                        .sections
                        .get(v.name.as_str())
                        .is_some_and(|s| s.split('.').any(|c| c == "rodata"))
                    {
                        "constant"
                    } else {
                        "global"
                    };
                    let tls = if v.thread_local { "thread_local " } else { "" };
                    let debug = self
                        .debug
                        .as_mut()
                        .map(|m| m.global(self.program, v))
                        .unwrap_or_default();
                    writeln!(
                        ir,
                        "{} = {}{tls}{external}{storage} <{{{types}}}> <{{{values}}}>{}, align {}{debug}",
                        symbol(&v.name),
                        self.linkage(&v.name, v.global),
                        self.section(&v.name, ","),
                        v.alignment.max(1)
                    )
                    .unwrap();
                }
                TackyTopLevel::StaticConstant(c) => {
                    let (t, v) = self.init(&c.init);
                    writeln!(
                        ir,
                        "{} = private constant {t} {v}, align {}",
                        symbol(&c.name),
                        c.alignment.max(1)
                    )
                    .unwrap();
                }
                TackyTopLevel::Alias { name, target } => {
                    writeln!(
                        ir,
                        "{} = {}alias i8, ptr {}",
                        symbol(name),
                        self.linkage(name, true),
                        symbol(target)
                    )
                    .unwrap();
                }
            }
        }
        for (name, call) in self.externals {
            let weak = self.weak.contains(name.as_str());
            let visibility = Self::visibility(self.visibility.get(name.as_str()));
            if call {
                let linkage = if weak { "extern_weak " } else { "dso_local " };
                writeln!(
                    ir,
                    "declare {linkage}{visibility}void {}(...)",
                    symbol(&name)
                )
                .unwrap();
            } else {
                let linkage = if weak { "extern_weak" } else { "external" };
                let tls = if self.program.thread_local_vars.contains(&name) {
                    " thread_local"
                } else {
                    ""
                };
                writeln!(
                    ir,
                    "{} = {linkage} {visibility}{tls} global i8",
                    symbol(&name)
                )
                .unwrap();
            }
        }
        let used: Vec<_> = self
            .used
            .iter()
            .filter(|&&n| self.definitions.contains(n))
            .map(|n| format!("ptr {}", symbol(n)))
            .collect();
        if !used.is_empty() {
            writeln!(
                ir,
                "@llvm.compiler.used = appending global [{} x ptr] [{}], section \"llvm.metadata\"",
                used.len(),
                used.join(", ")
            )
            .unwrap();
        }
        let small_data =
            self.machine.target.arch == Arch::Riscv64 && self.machine.options.freestanding;
        if small_data {
            // Keep kernel data in the sections named by the linker script.
            ir.push_str("!0 = !{i32 8, !\"SmallDataLimit\", i32 0}\n");
        }
        if let Some(debug) = self.debug {
            debug.emit(&mut ir, small_data);
        } else if small_data {
            ir.push_str("!llvm.module.flags = !{!0}\n");
        }
        Ok(ir)
    }
}
