//! DWARF 4 descriptions for rnqcc's assembly backends. Symbolic relocations
//! are left to the assembler, which also builds the line table from .loc.
use crate::types::*;
use gimli::{
    constants as dw,
    write::{
        Address, AttributeValue as Attr, DwarfUnit, EndianVec, Expression, LineProgram, LineString,
        Location, LocationList, RelocateWriter, Relocation, RelocationTarget, Sections, Unit,
        UnitEntryId,
    },
    Encoding, Format, LittleEndian, Register, SectionId,
};
use indexmap::IndexSet;
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Clone, Debug)]
pub(super) struct Buffer {
    pub(super) data: EndianVec<LittleEndian>,
    pub(super) relocations: Vec<Relocation>,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            data: EndianVec::new(LittleEndian),
            relocations: vec![],
        }
    }
}

impl RelocateWriter for Buffer {
    type Writer = EndianVec<LittleEndian>;
    fn writer(&self) -> &Self::Writer {
        &self.data
    }
    fn writer_mut(&mut self) -> &mut Self::Writer {
        &mut self.data
    }
    fn relocate(&mut self, r: Relocation) {
        self.relocations.push(r);
    }
}

fn scalar_type(
    unit: &mut Unit,
    cache: &mut HashMap<CType, UnitEntryId>,
    ty: CType,
) -> Option<UnitEntryId> {
    if let Some(id) = cache.get(&ty) {
        return Some(*id);
    }
    let (name, encoding) = match ty {
        CType::Int => ("int", dw::DW_ATE_signed),
        CType::Long => ("long", dw::DW_ATE_signed),
        CType::Short => ("short", dw::DW_ATE_signed),
        CType::Int128 => ("__int128", dw::DW_ATE_signed),
        CType::UInt => ("unsigned int", dw::DW_ATE_unsigned),
        CType::ULong => ("unsigned long", dw::DW_ATE_unsigned),
        CType::UShort => ("unsigned short", dw::DW_ATE_unsigned),
        CType::UInt128 => ("unsigned __int128", dw::DW_ATE_unsigned),
        CType::Bool => ("_Bool", dw::DW_ATE_boolean),
        CType::Char => ("char", dw::DW_ATE_signed_char),
        CType::SChar => ("signed char", dw::DW_ATE_signed_char),
        CType::UChar => ("unsigned char", dw::DW_ATE_unsigned_char),
        CType::UnsignedPlainChar => ("char", dw::DW_ATE_unsigned_char),
        CType::Float => ("float", dw::DW_ATE_float),
        CType::Double => ("double", dw::DW_ATE_float),
        CType::LongDouble => ("long double", dw::DW_ATE_float),
        CType::Pointer => {
            let id = unit.add(unit.root(), dw::DW_TAG_pointer_type);
            unit.get_mut(id)
                .set(dw::DW_AT_byte_size, Attr::Data1(ty.size() as u8));
            cache.insert(ty, id);
            return Some(id);
        }
        _ => return None,
    };
    let id = unit.add(unit.root(), dw::DW_TAG_base_type);
    let entry = unit.get_mut(id);
    entry.set(dw::DW_AT_name, Attr::String(name.as_bytes().to_vec()));
    entry.set(dw::DW_AT_encoding, Attr::Encoding(encoding));
    entry.set(dw::DW_AT_byte_size, Attr::Data1(ty.size() as u8));
    cache.insert(ty, id);
    Some(id)
}

#[derive(Default)]
struct Types {
    scalars: HashMap<CType, UnitEntryId>,
    tags: HashMap<String, UnitEntryId>,
}

impl Types {
    fn object(
        &mut self,
        unit: &mut Unit,
        program: &TackyProgram,
        name: &str,
    ) -> Option<UnitEntryId> {
        if let Some(full) = program.object_types.get(name) {
            self.describe(unit, program, full)
        } else if !program.array_sizes.contains_key(name) {
            scalar_type(unit, &mut self.scalars, *program.symbol_types.get(name)?)
        } else {
            None
        }
    }

    fn describe(
        &mut self,
        unit: &mut Unit,
        program: &TackyProgram,
        ty: &FullType,
    ) -> Option<UnitEntryId> {
        let root = unit.root();
        match ty {
            FullType::Scalar(ct) => scalar_type(unit, &mut self.scalars, *ct),
            FullType::Pointer(elem) => {
                let id = unit.add(root, dw::DW_TAG_pointer_type);
                unit.get_mut(id)
                    .set(dw::DW_AT_byte_size, Attr::Data1(pointer_size() as u8));
                if let Some(base) = self.describe(unit, program, elem) {
                    unit.get_mut(id).set(dw::DW_AT_type, Attr::UnitRef(base));
                }
                Some(id)
            }
            FullType::Array { elem, size }
            | FullType::Vector {
                elem, lanes: size, ..
            } => {
                let base = self.describe(unit, program, elem)?;
                let id = unit.add(root, dw::DW_TAG_array_type);
                unit.get_mut(id).set(dw::DW_AT_type, Attr::UnitRef(base));
                let dim = unit.add(id, dw::DW_TAG_subrange_type);
                if !is_vla_length(*size) {
                    unit.get_mut(dim)
                        .set(dw::DW_AT_count, Attr::Udata(*size as u64));
                }
                Some(id)
            }
            FullType::Struct(tag) => {
                if let Some(id) = self.tags.get(tag) {
                    return Some(*id);
                }
                let def = program.struct_defs.get(tag);
                let kind = if def.is_some_and(|d| d.is_union) {
                    dw::DW_TAG_union_type
                } else {
                    dw::DW_TAG_structure_type
                };
                let id = unit.add(root, kind);
                // Register before following self-referential pointers.
                self.tags.insert(tag.clone(), id);
                unit.get_mut(id)
                    .set(dw::DW_AT_name, Attr::String(source_name(tag)));
                let Some(def) = def else {
                    unit.get_mut(id)
                        .set(dw::DW_AT_declaration, Attr::FlagPresent);
                    return Some(id);
                };
                unit.get_mut(id)
                    .set(dw::DW_AT_byte_size, Attr::Udata(def.size as u64));
                for member in &def.members {
                    if member.bit_width == Some(0) {
                        continue;
                    }
                    let Some(mt) = self.describe(unit, program, &member.member_full_type) else {
                        continue;
                    };
                    let child = unit.add(id, dw::DW_TAG_member);
                    let die = unit.get_mut(child);
                    if !member.name.is_empty() {
                        die.set(
                            dw::DW_AT_name,
                            Attr::String(member.name.as_bytes().to_vec()),
                        );
                    }
                    die.set(dw::DW_AT_type, Attr::UnitRef(mt));
                    if let Some(width) = member.bit_width {
                        let bit = member.offset as u64 * 8 + u64::from(member.bit_offset);
                        die.set(dw::DW_AT_data_bit_offset, Attr::Udata(bit));
                        die.set(dw::DW_AT_bit_size, Attr::Udata(width.into()));
                    } else {
                        die.set(
                            dw::DW_AT_data_member_location,
                            Attr::Udata(member.offset as u64),
                        );
                    }
                }
                Some(id)
            }
            FullType::Function {
                return_type,
                params,
                variadic,
                ..
            } => {
                let id = unit.add(root, dw::DW_TAG_subroutine_type);
                if let Some(result) = self.describe(unit, program, return_type) {
                    unit.get_mut(id).set(dw::DW_AT_type, Attr::UnitRef(result));
                }
                for param in params {
                    if let Some(arg) = self.describe(unit, program, param) {
                        let child = unit.add(id, dw::DW_TAG_formal_parameter);
                        unit.get_mut(child).set(dw::DW_AT_type, Attr::UnitRef(arg));
                    }
                }
                if *variadic {
                    unit.add(id, dw::DW_TAG_unspecified_parameters);
                }
                Some(id)
            }
        }
    }
}

fn source_name(s: &str) -> Vec<u8> {
    s.split('.').next().unwrap_or(s).as_bytes().to_vec()
}

fn section_label(id: SectionId) -> String {
    format!(".Lrnq_sec{}", id.name())
}

fn bytes(text: &mut String, values: &[u8]) {
    for chunk in values.chunks(16) {
        text.push_str("\t.byte ");
        for (i, b) in chunk.iter().enumerate() {
            if i != 0 {
                text.push(',');
            }
            write!(text, "{b}").unwrap();
        }
        text.push('\n');
    }
}

fn write_section(
    text: &mut String,
    section: SectionId,
    buf: &Buffer,
    symbols: &[String],
) -> Result<(), String> {
    let data = buf.data.slice();
    if data.is_empty() || section == SectionId::DebugLine {
        return Ok(());
    }
    writeln!(
        text,
        "\t.section {},\"\",%progbits\n{}:",
        section.name(),
        section_label(section)
    )
    .unwrap();
    let mut cursor = 0;
    for r in &buf.relocations {
        bytes(text, &data[cursor..r.offset]);
        let directive = match r.size {
            8 => ".quad",
            4 => ".long",
            _ => return Err("unexpected DWARF relocation width".into()),
        };
        let symbol = match r.target {
            RelocationTarget::Symbol(id) => &symbols[id],
            RelocationTarget::Section(id) => &section_label(id),
        };
        writeln!(text, "\t{directive} {symbol}{:+}", r.addend).unwrap();
        cursor = r.offset + usize::from(r.size);
    }
    bytes(text, &data[cursor..]);
    Ok(())
}

fn symbol(names: &mut Vec<String>, name: String) -> Address {
    let symbol = names.len();
    names.push(name);
    Address::Symbol { symbol, addend: 0 }
}

pub(super) type LineRows = HashMap<String, (Vec<(u64, SourcePosition)>, u64)>;
pub(super) struct DebugSections {
    pub sections: Sections<Buffer>,
    pub symbols: Vec<String>,
}

pub(super) fn build(
    program: &TackyProgram,
    frames: &HashMap<String, DebugFrame>,
    files: &IndexSet<String>,
    target: Target,
    // Object encoders supply byte offsets. Text emitters use .loc instead.
    rows: &LineRows,
) -> Result<DebugSections, String> {
    let encoding = Encoding {
        format: Format::Dwarf32,
        version: 4,
        address_size: pointer_size() as u8,
    };
    let mut dwarf = DwarfUnit::new(encoding);
    let unit = &mut dwarf.unit;
    let root = unit.root();
    let path = files[0].as_bytes().to_vec();
    let mut lines = LineProgram::new(
        encoding,
        Default::default(),
        LineString::String(b".".to_vec()),
        LineString::String(path.clone()),
        None,
    );
    let file_ids: Vec<_> = files
        .iter()
        .map(|file| {
            lines.add_file(
                LineString::String(file.as_bytes().to_vec()),
                lines.default_directory(),
                None,
            )
        })
        .collect();
    unit.get_mut(root).set(dw::DW_AT_name, Attr::String(path));
    // Location lists use relocatable, absolute start/end symbols. The
    // compilation-unit base must remain zero even across linker sections.
    unit.get_mut(root)
        .set(dw::DW_AT_low_pc, Attr::Address(Address::Constant(0)));
    unit.get_mut(root)
        .set(dw::DW_AT_producer, Attr::String(b"rnqcc".to_vec()));
    unit.get_mut(root)
        .set(dw::DW_AT_language, Attr::Language(dw::DW_LANG_C99));
    let mut symbols = Vec::new();
    let mut types = Types::default();
    for item in &program.top_level {
        if let TackyTopLevel::StaticVar(v) = item {
            if v.thread_local || v.name.starts_with("__rnqcc_") {
                continue;
            }
            let Some(ty) = types.object(unit, program, &v.name) else {
                continue;
            };
            let id = unit.add(root, dw::DW_TAG_variable);
            let var = unit.get_mut(id);
            var.set(dw::DW_AT_name, Attr::String(source_name(&v.name)));
            if v.global {
                var.set(dw::DW_AT_external, Attr::FlagPresent);
            }
            var.set(dw::DW_AT_type, Attr::UnitRef(ty));
            let mut location = Expression::new();
            location.op_addr(symbol(&mut symbols, target.show_symbol(&v.name)));
            var.set(dw::DW_AT_location, Attr::Exprloc(location));
            continue;
        }
        let TackyTopLevel::Function(f) = item else {
            continue;
        };
        let Some(frame) = frames.get(&f.name) else {
            continue;
        };
        let Some(pos) = f.body.iter().find_map(|inst| match inst {
            TackyInstr::SourceLine(pos) => Some(*pos),
            _ => None,
        }) else {
            continue;
        };
        let name = target.show_symbol(&f.name);
        let entry = symbol(&mut symbols, name.clone());
        let body = symbol(&mut symbols, format!(".Lrnq_body_{name}"));
        let end = symbol(&mut symbols, format!(".Lrnq_end_{name}"));
        if let Some((positions, size)) = rows.get(&f.name) {
            lines.begin_sequence(Some(entry));
            for (i, (offset, pos)) in positions.iter().enumerate() {
                let row = lines.row();
                row.address_offset = *offset;
                row.file = file_ids[pos.file - 1];
                row.line = pos.line as u64;
                row.column = pos.column as u64;
                row.prologue_end = i == 1;
                lines.generate_row();
            }
            lines.end_sequence(*size);
        }
        let id = unit.add(root, dw::DW_TAG_subprogram);
        let ty = scalar_type(unit, &mut types.scalars, f.return_type);
        let sub = unit.get_mut(id);
        sub.set(dw::DW_AT_name, Attr::String(f.name.as_bytes().to_vec()));
        if f.global {
            sub.set(dw::DW_AT_external, Attr::FlagPresent);
        }
        sub.set(
            dw::DW_AT_decl_file,
            Attr::FileIndex(Some(file_ids[pos.file - 1])),
        );
        sub.set(dw::DW_AT_decl_line, Attr::Udata(pos.line as u64));
        sub.set(dw::DW_AT_low_pc, Attr::Address(entry));
        sub.set(dw::DW_AT_high_pc, Attr::Address(end));
        if let Some(ty) = ty {
            sub.set(dw::DW_AT_type, Attr::UnitRef(ty));
        }
        let mut base = Expression::new();
        base.op_reg(Register(frame.register));
        sub.set(dw::DW_AT_frame_base, Attr::Exprloc(base));
        // Keep parameters in source order. Debug output must be reproducible
        // independently of the order in which the backend allocated slots.
        let mut variables: Vec<_> = frame
            .slots
            .iter()
            .filter(|(name, _)| !name.starts_with("__rnqcc_"))
            .collect();
        variables.sort_by_key(|(name, _)| {
            (
                f.params
                    .iter()
                    .position(|p| p == *name)
                    .unwrap_or(usize::MAX),
                *name,
            )
        });
        for (name, offset) in variables {
            let Some(ty) = types.object(unit, program, name) else {
                continue;
            };
            let tag = if f.params.contains(name) {
                dw::DW_TAG_formal_parameter
            } else {
                dw::DW_TAG_variable
            };
            let var = unit.add(id, tag);
            let mut data = Expression::new();
            data.op_fbreg(*offset);
            let loc = unit.locations.add(LocationList(vec![Location::StartEnd {
                begin: body,
                end,
                data,
            }]));
            let die = unit.get_mut(var);
            die.set(dw::DW_AT_name, Attr::String(source_name(name)));
            die.set(dw::DW_AT_type, Attr::UnitRef(ty));
            die.set(dw::DW_AT_location, Attr::LocationListRef(loc));
        }
    }
    unit.line_program = lines;
    let mut sections = Sections::new(Buffer::default());
    dwarf.write(&mut sections).map_err(|e| e.to_string())?;
    Ok(DebugSections { sections, symbols })
}

pub(crate) fn assembly(
    program: &TackyProgram,
    asm: &AsmProgram,
    files: &IndexSet<String>,
    target: Target,
) -> Result<String, String> {
    let DebugSections { sections, symbols } =
        build(program, &asm.debug_frames, files, target, &HashMap::new())?;
    let mut text = format!(
        "\t.section .debug_line,\"\",%progbits\n{}:\n",
        section_label(SectionId::DebugLine)
    );
    sections.for_each(|id, buf| write_section(&mut text, id, buf, &symbols))?;
    text.push_str("\t.text\n");
    Ok(text)
}
