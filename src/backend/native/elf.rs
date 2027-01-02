//! Bind definitions before resolving references. This also handles forward
//! declarations, recursive calls, static pointer initializers and weak names.
use super::*;
use object::{
    write::{Object, Relocation, StandardSection, Symbol, SymbolSection},
    Architecture, BinaryFormat, Endianness, FileFlags, RelocationFlags, SectionKind, SymbolFlags,
    SymbolKind, SymbolScope,
};
use std::collections::HashSet;

pub(super) struct Elf {
    pub object: Object<'static>,
    target: Target,
    weak: HashSet<String>,
    tls: HashSet<String>,
    visibility: HashMap<String, ElfVisibility>,
    placed: HashMap<String, String>,
    sections: HashMap<String, SectionId>,
    pending: Vec<(SectionId, u64, Fixup)>,
    pub debug_offsets: HashMap<String, (SectionId, u64)>,
}

fn elf_flags(
    visibility: Option<&ElfVisibility>,
    weak: bool,
    kind: SymbolKind,
) -> SymbolFlags<SectionId, object::write::SymbolId> {
    let st_other = match visibility {
        Some(ElfVisibility::Hidden) => abi::STV_HIDDEN,
        Some(ElfVisibility::Protected) => abi::STV_PROTECTED,
        Some(ElfVisibility::Internal) => abi::STV_INTERNAL,
        _ => return SymbolFlags::None,
    };
    let binding = if weak { abi::STB_WEAK } else { abi::STB_GLOBAL };
    let ty = match kind {
        SymbolKind::Text => abi::STT_FUNC,
        SymbolKind::Data => abi::STT_OBJECT,
        SymbolKind::Tls => abi::STT_TLS,
        _ => abi::STT_NOTYPE,
    };
    SymbolFlags::Elf {
        st_info: (binding << 4) | ty,
        st_other,
    }
}

impl Elf {
    pub fn new(target: Target, file: &str, p: &TackyProgram, soft_float: bool) -> Self {
        let architecture = match target.arch {
            Arch::X86_64 => Architecture::X86_64,
            Arch::I386 | Arch::Code16 => Architecture::I386,
            Arch::Riscv64 => Architecture::Riscv64,
            Arch::AArch64 => Architecture::Aarch64,
        };
        let mut object = Object::new(BinaryFormat::Elf, architecture, Endianness::Little);
        if target.arch == Arch::Riscv64 && !soft_float {
            object.flags = FileFlags::Elf {
                os_abi: 0,
                abi_version: 0,
                e_flags: abi::EF_RISCV_FLOAT_ABI_DOUBLE,
            };
        }
        object.add_file_symbol(file.as_bytes().to_vec());
        object.add_section(Vec::new(), b".note.GNU-stack".to_vec(), SectionKind::Other);
        let mut weak = HashSet::new();
        let mut visibility = HashMap::new();
        let mut placed = HashMap::new();
        for item in &p.top_level {
            if let TackyTopLevel::StaticVar(v) = item {
                match SymbolAttribute::from_marker(&v.name) {
                    Some((SymbolAttribute::Visibility(v), n)) => {
                        visibility.insert(target.show_symbol(n), v);
                    }
                    Some((SymbolAttribute::Weak, n)) => {
                        weak.insert(target.show_symbol(n));
                    }
                    Some((SymbolAttribute::Section(section), n)) => {
                        placed.insert(n.to_owned(), section);
                    }
                    _ => (),
                }
            }
        }
        Self {
            object,
            target,
            weak,
            tls: p.thread_local_vars.clone(),
            visibility,
            placed,
            sections: HashMap::new(),
            pending: vec![],
            debug_offsets: HashMap::new(),
        }
    }

    // Only definitions bound within this DSO can use direct addresses.
    // An undefined weak reference may resolve to zero even with hidden visibility.
    pub fn local_definitions<'a>(&self, p: &'a TackyProgram) -> IndexSet<&'a str> {
        p.top_level
            .iter()
            .filter_map(|item| {
                let (name, global) = match item {
                    TackyTopLevel::Function(f) => (&f.name, f.global),
                    TackyTopLevel::StaticVar(v) => (&v.name, v.global),
                    TackyTopLevel::StaticConstant(c) => (&c.name, false),
                    TackyTopLevel::Alias { name, .. } => (name, true),
                };
                let local = !global
                    || !matches!(
                        self.visibility.get(&self.target.show_symbol(name)),
                        None | Some(ElfVisibility::Default)
                    );
                local.then_some(name.as_str())
            })
            .collect()
    }

    fn section(&mut self, name: &str, default: StandardSection) -> SectionId {
        // The parser emits pointer objects for constructor/destructor
        // functions. Their ELF section type makes the linker retain them
        // under --gc-sections and places them in the startup arrays.
        let array = if name.starts_with("__rnqcc_ctor_") {
            Some((".init_array", abi::SHT_INIT_ARRAY))
        } else if name.starts_with("__rnqcc_dtor_") {
            Some((".fini_array", abi::SHT_FINI_ARRAY))
        } else {
            None
        };
        if let Some((section, ty)) = array {
            return *self.sections.entry(section.into()).or_insert_with(|| {
                let id = self.object.add_section(
                    vec![],
                    section.as_bytes().to_vec(),
                    SectionKind::Elf(ty),
                );
                self.object.section_mut(id).flags = object::SectionFlags::Elf {
                    sh_flags: (abi::SHF_ALLOC | abi::SHF_WRITE).into(),
                };
                id
            });
        }
        if let Some(placement) = self.placed.get(name) {
            *self.sections.entry(placement.clone()).or_insert_with(|| {
                let kind = if matches!(
                    default,
                    StandardSection::Tls | StandardSection::UninitializedTls
                ) {
                    default.kind()
                } else if default == StandardSection::UninitializedData {
                    SectionKind::UninitializedData
                } else if default == StandardSection::Text {
                    SectionKind::Text
                } else if placement.split('.').any(|s| s == "rodata") {
                    SectionKind::ReadOnlyData
                } else {
                    SectionKind::Data
                };
                self.object
                    .add_section(vec![], placement.as_bytes().to_vec(), kind)
            })
        } else {
            self.object.section_id(default)
        }
    }

    fn define(
        &mut self,
        name: &str,
        global: bool,
        kind: SymbolKind,
        section: SectionId,
        value: u64,
        size: u64,
    ) {
        let name = self.target.show_symbol(name);
        self.object.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value,
            size,
            kind,
            scope: if global {
                SymbolScope::Dynamic
            } else {
                SymbolScope::Compilation
            },
            weak: self.weak.contains(&name),
            section: SymbolSection::Section(section),
            flags: if global {
                elf_flags(self.visibility.get(&name), self.weak.contains(&name), kind)
            } else {
                SymbolFlags::None
            },
        });
    }

    pub fn alias(&mut self, name: &str, target: &str) -> Result<(), String> {
        let target = self.target.show_symbol(target);
        let id = self
            .object
            .symbol_id(target.as_bytes())
            .ok_or_else(|| format!("undefined alias target {target}"))?;
        let s = self.object.symbol(id);
        let section = s.section.id().ok_or("undefined ELF alias")?;
        self.define(name, true, s.kind, section, s.value, s.size);
        Ok(())
    }

    pub fn function(
        &mut self,
        f: &TackyFunction,
        code: &Code,
        alignment: usize,
    ) -> Result<(), String> {
        let sec = self.section(&f.name, StandardSection::Text);
        let start = self
            .object
            .append_section_data(sec, &code.bytes, alignment.max(4) as u64);
        self.define(&f.name, f.global, SymbolKind::Text, sec, start, code.pc());
        let n = self.target.show_symbol(&f.name);
        self.debug_offsets
            .insert(format!(".Lrnq_body_{n}"), (sec, start + code.body));
        self.debug_offsets
            .insert(format!(".Lrnq_end_{n}"), (sec, start + code.pc()));
        for (anchor, offset) in &code.anchors {
            self.define(anchor, false, SymbolKind::Text, sec, start + *offset, 0);
        }
        for r in &code.fixups {
            self.pending.push((
                sec,
                start,
                Fixup {
                    kind: r.kind,
                    offset: r.offset,
                    target: r.target.clone(),
                    addend: r.addend,
                },
            ));
        }
        Ok(())
    }

    pub fn data(
        &mut self,
        name: &str,
        init: &[StaticInit],
        alignment: usize,
        global: bool,
        readonly: bool,
    ) -> Result<(), String> {
        let align = alignment.max(1) as u64;
        if !align.is_power_of_two() {
            return Err("invalid native ELF alignment".into());
        }
        let size = init
            .iter()
            .try_fold(0usize, |n, x| n.checked_add(x.byte_size()))
            .ok_or("static object too large")?;
        let tls = self.tls.contains(name);
        let bss = !readonly
            && self
                .placed
                .get(name)
                .is_none_or(|n| n == ".bss" || n.starts_with(".bss."))
            && init.iter().all(|x| matches!(x, StaticInit::ZeroInit(_)));
        let default = if tls && bss {
            StandardSection::UninitializedTls
        } else if tls {
            StandardSection::Tls
        } else if bss {
            StandardSection::UninitializedData
        } else if readonly {
            StandardSection::ReadOnlyData
        } else {
            StandardSection::Data
        };
        let sec = self.section(name, default);
        let start = if bss {
            self.object.append_section_bss(sec, size as u64, align)
        } else {
            let mut data = Code::default();
            data.bytes.try_reserve(size).map_err(|e| e.to_string())?;
            let kind = match self.target.arch {
                Arch::X86_64 => abi::R_X86_64_64,
                Arch::I386 | Arch::Code16 => abi::R_386_32,
                Arch::AArch64 => abi::R_AARCH64_ABS64,
                Arch::Riscv64 => abi::R_RISCV_64,
            };
            for value in init {
                use StaticInit::*;
                let len = value.byte_size();
                let bits = match value {
                    IntInit(v) => *v as u128,
                    UIntInit(v) => *v as u128,
                    LongInit(v) => *v as u128,
                    ULongInit(v) => *v as u128,
                    Int128Init(v) => *v as u128,
                    UInt128Init(v) => *v,
                    CharInit(v) => *v as u128,
                    UCharInit(v) => *v as u128,
                    ShortInit(v) => *v as u128,
                    UShortInit(v) => *v as u128,
                    DoubleInit(v) => v.to_bits() as u128,
                    FloatInit(v) => v.to_bits() as u128,
                    LongDoubleInit(v) if self.target.arch.is_x86() => v.x87_bits(),
                    LongDoubleInit(v) => v.quad_bits(),
                    ZeroInit(n) => {
                        data.bytes.resize(data.bytes.len() + n, 0);
                        continue;
                    }
                    StringInit(s, nul) => {
                        data.bytes.extend(c_string_bytes(s));
                        if *nul {
                            data.bytes.push(0);
                        }
                        continue;
                    }
                    PointerInit(name) => {
                        data.fix(kind, name, 0);
                        0
                    }
                    PointerInitOffset(name, addend) => {
                        data.fix(kind, name, *addend);
                        0
                    }
                    LabelDiffInit(..) => {
                        return Err("native ELF cannot emit a static label difference".into())
                    }
                };
                data.bytes.extend(&bits.to_le_bytes()[..len]);
            }
            let start = self.object.append_section_data(sec, &data.bytes, align);
            for fix in data.fixups {
                self.pending.push((sec, start, fix));
            }
            start
        };
        let kind = if tls {
            SymbolKind::Tls
        } else {
            SymbolKind::Data
        };
        self.define(name, global, kind, sec, start, size as u64);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let mut external = HashMap::new();
        for (sec, start, r) in self.pending {
            let kind = if self.tls.contains(&r.target) {
                SymbolKind::Tls
            } else {
                SymbolKind::Unknown
            };
            let name = self.target.show_symbol(&r.target);
            let symbol = self.object.symbol_id(name.as_bytes()).unwrap_or_else(|| {
                *external.entry(name.clone()).or_insert_with(|| {
                    self.object.add_symbol(Symbol {
                        name: name.as_bytes().to_vec(),
                        value: 0,
                        size: 0,
                        kind,
                        scope: SymbolScope::Unknown,
                        weak: self.weak.contains(&name),
                        section: SymbolSection::Undefined,
                        flags: elf_flags(
                            self.visibility.get(&name),
                            self.weak.contains(&name),
                            kind,
                        ),
                    })
                })
            });
            self.object
                .add_relocation(
                    sec,
                    Relocation {
                        offset: start + r.offset,
                        symbol,
                        addend: r.addend,
                        flags: RelocationFlags::Elf { r_type: r.kind },
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        self.object.write().map_err(|e| e.to_string())
    }
}
