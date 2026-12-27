//! Serialize the same compilation unit used by the text emitters. Debug
//! addresses use ordinary ELF relocations, including section-relative rows.
use super::*;
use crate::backend::dwarf::DebugSections;
use gimli::write::RelocationTarget;
use object::{write::Relocation, RelocationEncoding, RelocationFlags, RelocationKind, SectionKind};

pub(super) type Unwind = (String, u32, Vec<(u32, Cfi)>);

pub(super) fn unwind(
    data: &mut DebugSections,
    arch: Arch,
    records: Vec<Unwind>,
) -> Result<(), String> {
    use gimli::write::{Address, CommonInformationEntry, FrameDescriptionEntry, FrameTable};
    let (sp, ra) = match arch {
        Arch::X86_64 => (7, 16),
        Arch::Code16 | Arch::I386 => (4, 8),
        Arch::AArch64 => (31, 30),
        Arch::Riscv64 => (2, 1),
    };
    let word = pointer_size() as i32;
    let encoding = gimli::Encoding {
        format: gimli::Format::Dwarf32,
        version: 4,
        address_size: word as u8,
    };
    let mut table = FrameTable::default();
    let mut cie = CommonInformationEntry::new(encoding, 1, -(word as i8), DwarfReg(ra));
    if arch.is_x86() {
        cie.add_instruction(Cfi::Cfa(DwarfReg(sp), word));
        cie.add_instruction(Cfi::Offset(DwarfReg(ra), -word));
    } else {
        cie.add_instruction(Cfi::Cfa(DwarfReg(sp), 0));
        cie.add_instruction(Cfi::SameValue(DwarfReg(ra)));
    }
    let cie = table.add_cie(cie);
    for (name, len, instructions) in records {
        let addr = Address::Symbol {
            symbol: data.symbols.len(),
            addend: 0,
        };
        data.symbols.push(name);
        let mut fde = FrameDescriptionEntry::new(addr, len);
        for (offset, operation) in instructions {
            if offset < len {
                fde.add_instruction(offset, operation);
            }
        }
        table.add_fde(cie, fde);
    }
    table
        .write_debug_frame(&mut data.sections.debug_frame)
        .map_err(|e| e.to_string())
}

pub(super) fn emit(elf: &mut elf::Elf, data: DebugSections) -> Result<(), String> {
    let obj = &mut elf.object;
    let mut ids = HashMap::new();
    data.sections.for_each(|id, b| {
        if !b.data.slice().is_empty() {
            let section =
                obj.add_section(vec![], id.name().as_bytes().to_vec(), SectionKind::Debug);
            obj.append_section_data(section, b.data.slice(), 1);
            ids.insert(id, section);
        }
        Ok::<_, String>(())
    })?;
    data.sections.for_each(|id, b| {
        for r in &b.relocations {
            let mut addend = r.addend;
            let symbol = match r.target {
                RelocationTarget::Symbol(i) => {
                    let name = &data.symbols[i];
                    if let Some(&(sec, offset)) = elf.debug_offsets.get(name) {
                        addend += offset as i64;
                        obj.section_symbol(sec)
                    } else {
                        obj.symbol_id(name.as_bytes())
                            .ok_or_else(|| format!("missing debug symbol {name}"))?
                    }
                }
                RelocationTarget::Section(section) => {
                    obj.section_symbol(*ids.get(&section).ok_or("missing DWARF section")?)
                }
            };
            obj.add_relocation(
                ids[&id],
                Relocation {
                    offset: r.offset as u64,
                    symbol,
                    addend,
                    flags: RelocationFlags::Generic {
                        kind: RelocationKind::Absolute,
                        encoding: RelocationEncoding::Generic,
                        size: r.size * 8,
                    },
                },
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}
