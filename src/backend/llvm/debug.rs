//! Build LLVM debug metadata alongside IR. Attach variable declarations to
//! the same allocas used for code generation, so promotion and spilling
//! update the debug locations along with the program.
use super::*;

pub(super) struct Metadata {
    nodes: Vec<String>,
    files: Vec<usize>,
    unit: usize,
    types: HashMap<CType, usize>,
    tags: HashMap<String, usize>,
    globals: Vec<String>,
    optimized: bool,
}

pub(super) struct Scope {
    subprogram: usize,
    file: usize,
    position: SourcePosition,
    location: usize,
    includes: HashMap<usize, usize>,
}

impl Metadata {
    // !0 is reserved for the RV64 SmallDataLimit flag.
    fn add(&mut self, data: String) -> usize {
        self.nodes.push(data);
        self.nodes.len()
    }

    pub(super) fn new(files: &indexmap::IndexSet<String>, optimized: bool) -> Self {
        let mut meta = Self {
            nodes: Vec::new(),
            files: Vec::new(),
            unit: 0,
            types: HashMap::new(),
            tags: HashMap::new(),
            globals: Vec::new(),
            optimized,
        };
        let dir = std::env::current_dir().unwrap_or_default();
        let dir = escape(dir.to_string_lossy().as_bytes());
        for path in files {
            let id = meta.add(format!(
                "!DIFile(filename: \"{}\", directory: \"{dir}\")",
                escape(path.as_bytes())
            ));
            meta.files.push(id);
        }
        meta.unit = meta.add(format!(
            "distinct !DICompileUnit(language: DW_LANG_C99, file: !{}, producer: \"rnqcc\", isOptimized: {optimized}, runtimeVersion: 0, emissionKind: FullDebug)",
            meta.files[0]
        ));
        meta
    }

    fn type_id(&mut self, ctype: CType) -> String {
        if let Some(id) = self.types.get(&ctype) {
            return format!("!{id}");
        }
        let size = ctype.size() * 8;
        let node = if ctype == CType::Pointer {
            format!("!DIDerivedType(tag: DW_TAG_pointer_type, baseType: null, size: {size})")
        } else {
            let (name, enc) = match ctype {
                CType::Bool => ("_Bool", "boolean"),
                CType::Char => ("char", "signed_char"),
                CType::UnsignedPlainChar => ("char", "unsigned_char"),
                CType::UChar => ("unsigned char", "unsigned_char"),
                CType::SChar => ("signed char", "signed_char"),
                CType::Short => ("short", "signed"),
                CType::UShort => ("unsigned short", "unsigned"),
                CType::Int => ("int", "signed"),
                CType::UInt => ("unsigned int", "unsigned"),
                CType::Long => ("long long", "signed"),
                CType::ULong => ("unsigned long long", "unsigned"),
                CType::Int128 => ("__int128", "signed"),
                CType::UInt128 => ("unsigned __int128", "unsigned"),
                CType::Float => ("float", "float"),
                CType::Double => ("double", "float"),
                CType::LongDouble => ("long double", "float"),
                _ => return "null".into(),
            };
            format!("!DIBasicType(name: \"{name}\", size: {size}, encoding: DW_ATE_{enc})")
        };
        let id = self.add(node);
        self.types.insert(ctype, id);
        format!("!{id}")
    }

    fn describe(&mut self, p: &TackyProgram, ty: &FullType) -> String {
        let node = match ty {
            FullType::Scalar(ct) => return self.type_id(*ct),
            FullType::Pointer(elem) => {
                let base = self.describe(p, elem);
                format!(
                    "!DIDerivedType(tag: DW_TAG_pointer_type, baseType: {base}, size: {})",
                    pointer_size() * 8
                )
            }
            FullType::Array { elem, size }
            | FullType::Vector {
                elem, lanes: size, ..
            } => {
                let base = self.describe(p, elem);
                if base == "null" || is_vla_length(*size) {
                    return "null".into();
                }
                let bits = ty.byte_size_with(&p.struct_defs).saturating_mul(8);
                let count = self.add(format!("!DISubrange(count: {size})"));
                let elements = self.add(format!("!{{!{count}}}"));
                format!("!DICompositeType(tag: DW_TAG_array_type, baseType: {base}, size: {bits}, elements: !{elements})")
            }
            FullType::Struct(tag) => {
                if let Some(id) = self.tags.get(tag) {
                    return format!("!{id}");
                }
                // Reserve a distinct node before diving into recursive fields.
                let id = self.add(String::new());
                self.tags.insert(tag.clone(), id);
                let name = escape(tag.split('.').next().unwrap_or(tag).as_bytes());
                if let Some(def) = p.struct_defs.get(tag) {
                    let kind = if def.is_union { "union" } else { "structure" };
                    let mut fields = Vec::new();
                    for m in &def.members {
                        if m.bit_width == Some(0) {
                            continue;
                        }
                        let mt = self.describe(p, &m.member_full_type);
                        if mt == "null" {
                            continue;
                        }
                        let field = escape(m.name.as_bytes());
                        let offset = m.offset * 8 + usize::from(m.bit_offset);
                        let bits = m.bit_width.map_or(m.size * 8, usize::from);
                        let flags = if m.bit_width.is_some() {
                            ", flags: DIFlagBitField"
                        } else {
                            ""
                        };
                        let member = self.add(format!("!DIDerivedType(tag: DW_TAG_member, name: \"{field}\", scope: !{id}, baseType: {mt}, size: {bits}, offset: {offset}{flags})"));
                        fields.push(format!("!{member}"));
                    }
                    let group = self.add(format!("!{{{}}}", fields.join(", ")));
                    self.nodes[id-1] = format!("distinct !DICompositeType(tag: DW_TAG_{kind}_type, name: \"{name}\", size: {}, elements: !{group})", def.size*8);
                } else {
                    self.nodes[id-1] = format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", flags: DIFlagFwdDecl)");
                }
                return format!("!{id}");
            }
            FullType::Function {
                return_type,
                params,
                variadic,
                ..
            } => {
                let mut types = vec![self.describe(p, return_type)];
                for param in params {
                    types.push(self.describe(p, param));
                }
                if *variadic {
                    types.push("null".into());
                }
                let list = self.add(format!("!{{{}}}", types.join(", ")));
                format!("!DISubroutineType(types: !{list})")
            }
        };
        format!("!{}", self.add(node))
    }

    fn object_type(&mut self, p: &TackyProgram, name: &str) -> String {
        if let Some(ty) = p.object_types.get(name) {
            self.describe(p, ty)
        } else {
            self.type_id(p.symbol_types.get(name).copied().unwrap_or(CType::Void))
        }
    }

    pub(super) fn global(&mut self, p: &TackyProgram, v: &TackyStaticVar) -> String {
        if v.name.starts_with("__rnqcc_") || v.thread_local {
            return String::new();
        }
        let ty = self.object_type(p, &v.name);
        if ty == "null" {
            return String::new();
        }
        let name = escape(v.name.split('.').next().unwrap_or(&v.name).as_bytes());
        let var = self.add(format!("distinct !DIGlobalVariable(name: \"{name}\", scope: !{}, file: !{}, type: {ty}, isLocal: {}, isDefinition: true)", self.unit, self.files[0], !v.global));
        let expr = self.add(format!(
            "!DIGlobalVariableExpression(var: !{var}, expr: !DIExpression())"
        ));
        self.globals.push(format!("!{expr}"));
        format!(", !dbg !{expr}")
    }

    pub(super) fn function(&mut self, f: &TackyFunction, program: &TackyProgram) -> Scope {
        let position = f
            .body
            .iter()
            .find_map(|inst| match inst {
                TackyInstr::SourceLine(pos) => Some(*pos),
                _ => None,
            })
            .unwrap_or(SourcePosition {
                file: 1,
                line: 1,
                column: 1,
            });
        let mut types = vec![self.type_id(f.return_type)];
        for p in &f.params {
            types.push(self.type_id(program.symbol_types.get(p).copied().unwrap_or(CType::Int)));
        }
        if f.variadic {
            types.push("null".to_owned());
        }
        let file = self.files[position.file - 1];
        let params = self.add(format!("!{{{}}}", types.join(", ")));
        let signature = self.add(format!("!DISubroutineType(types: !{params})"));
        let mut flags = "DISPFlagDefinition".to_string();
        if !f.global {
            flags.push_str(" | DISPFlagLocalToUnit");
        }
        if self.optimized {
            flags.push_str(" | DISPFlagOptimized");
        }
        let subprogram = self.add(format!(
            "distinct !DISubprogram(name: \"{}\", scope: !{file}, file: !{file}, line: {}, type: !{signature}, scopeLine: {}, spFlags: {flags}, unit: !{})",
            escape(f.name.as_bytes()), position.line, position.line, self.unit
        ));
        let mut scope = Scope {
            subprogram,
            file,
            position,
            location: 0,
            includes: HashMap::new(),
        };
        scope.set_position(self, position);
        scope
    }

    pub(super) fn emit(mut self, ir: &mut String, small_data: bool) {
        if !self.globals.is_empty() {
            let globals = self.add(format!("!{{{}}}", self.globals.join(", ")));
            let unit = &mut self.nodes[self.unit - 1];
            unit.pop();
            write!(unit, ", globals: !{globals})").unwrap();
        }
        let version = self.add("!{i32 2, !\"Debug Info Version\", i32 3}".into());
        let dwarf = self.add("!{i32 7, !\"Dwarf Version\", i32 4}".into());
        let extra = if small_data { ", !0" } else { "" };
        writeln!(
            ir,
            "declare void @llvm.dbg.declare(metadata, metadata, metadata)"
        )
        .unwrap();
        writeln!(ir, "!llvm.module.flags = !{{!{version}, !{dwarf}{extra}}}").unwrap();
        writeln!(ir, "!llvm.dbg.cu = !{{!{}}}", self.unit).unwrap();
        for (index, node) in self.nodes.iter().enumerate() {
            writeln!(ir, "!{} = {node}", index + 1).unwrap();
        }
    }
}

impl Scope {
    pub(super) fn set_position(&mut self, meta: &mut Metadata, pos: SourcePosition) {
        let file = meta.files[pos.file - 1];
        let base = self.subprogram;
        let scope = if file == self.file {
            base
        } else {
            *self.includes.entry(file).or_insert_with(|| {
                meta.add(format!(
                    "!DILexicalBlockFile(scope: !{base}, file: !{file}, discriminator: 0)"
                ))
            })
        };
        self.position = pos;
        self.location = meta.add(format!(
            "!DILocation(line: {}, column: {}, scope: !{scope})",
            pos.line,
            pos.column.min(65535)
        ));
    }

    pub(super) fn definition(&self) -> String {
        format!(" !dbg !{}", self.subprogram)
    }

    pub(super) fn location(&self) -> usize {
        self.location
    }

    pub(super) fn variable(
        &self,
        meta: &mut Metadata,
        name: &str,
        param: Option<usize>,
        program: &TackyProgram,
        slot: &str,
    ) -> String {
        let ty = meta.object_type(program, name);
        if ty == "null" {
            return String::new();
        }
        let arg = param.map_or(String::new(), |n| format!("arg: {}, ", n + 1));
        let name = escape(name.split('.').next().unwrap_or(name).as_bytes());
        let var =
            meta.add(format!(
            "!DILocalVariable(name: \"{name}\", {arg}scope: !{}, file: !{}, line: {}, type: {ty})",
            self.subprogram, meta.files[self.position.file-1], self.position.line
        ));
        format!("  call void @llvm.dbg.declare(metadata ptr {slot}, metadata !{var}, metadata !DIExpression()), !dbg !{}\n", self.location)
    }
}
