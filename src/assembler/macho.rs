//! Writes Mach-O object files.

use super::{FixupKind, Output, Relocation};
use crate::target::Arch;
use std::collections::HashMap;

const TYPE_MASK: u32 = 0xff;
pub(super) const ZERO_FILL: u32 = 1;
const CSTRING: u32 = 2;
const THREAD_ZERO_FILL: u32 = 0x12;

pub(super) fn is_zero_fill(flags: u32) -> bool {
    matches!(flags & TYPE_MASK, ZERO_FILL | THREAD_ZERO_FILL)
}

/// Whether the linker divides the section by its contents.
pub(super) fn is_literal(flags: u32) -> bool {
    matches!(flags & TYPE_MASK, 2..=5)
}

pub(super) fn section_flags(segment: &str, name: &str, attributes: &[&str]) -> Option<u32> {
    if segment.len() > 16 || name.len() > 16 {
        return None;
    }
    let Some((kind, attributes)) = attributes.split_first() else {
        return Some(match (segment, name) {
            ("__TEXT", "__text") => 0x8000_0000,
            ("__TEXT", "__cstring") => CSTRING,
            ("__DATA", "__bss") => ZERO_FILL,
            _ => 0,
        });
    };
    let mut flags = match *kind {
        "regular" => 0,
        "zerofill" => ZERO_FILL,
        "cstring_literals" => CSTRING,
        "4byte_literals" => 3,
        "8byte_literals" => 4,
        "16byte_literals" => 0xe,
        "literal_pointers" => 5,
        "mod_init_funcs" => 9,
        "mod_term_funcs" => 10,
        "coalesced" => 11,
        "thread_local_regular" => 0x11,
        "thread_local_zerofill" => THREAD_ZERO_FILL,
        "thread_local_variables" => 0x13,
        _ => return None,
    };
    for attribute in attributes.iter().flat_map(|a| a.split('+')) {
        flags |= match attribute {
            "" | "none" => 0,
            "pure_instructions" => 0x8000_0000,
            "no_toc" => 0x4000_0000,
            "strip_static_syms" => 0x2000_0000,
            "no_dead_strip" => 0x1000_0000,
            "live_support" => 0x0800_0000,
            "debug" => 0x0200_0000,
            _ => return None,
        };
    }
    Some(flags)
}

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn u8(&mut self, value: u8) {
        self.out.push(value);
    }
    fn u16(&mut self, value: u16) {
        self.out.extend(value.to_le_bytes());
    }
    fn u32(&mut self, value: u32) {
        self.out.extend(value.to_le_bytes());
    }
    fn u64(&mut self, value: u64) {
        self.out.extend(value.to_le_bytes());
    }
    fn name(&mut self, name: &str) {
        let mut bytes = [0; 16];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        self.out.extend(bytes);
    }
    fn align(&mut self, to: usize) {
        self.out.resize(self.out.len().next_multiple_of(to), 0);
    }
}

/// One entry of a relocation table.
struct Entry {
    address: u32,
    value: u32,
    external: bool,
    relative: bool,
    log_size: u32,
    kind: u32,
}

/// Adds the entries for a relocation, and stores the part of its value that
/// belongs in the section.
fn relocate(
    relocation: &Relocation,
    arch: Arch,
    data: &mut [u8],
    symbols: &HashMap<&str, u32>,
    entries: &mut Vec<Entry>,
) -> Option<()> {
    use FixupKind::*;
    let address = u32::try_from(relocation.address).ok()?;
    let symbol = *symbols.get(relocation.symbol.as_str())?;
    let mut push = |value, external, relative, log_size, kind| {
        entries.push(Entry {
            address,
            value,
            external,
            relative,
            log_size,
            kind,
        });
    };
    let at = relocation.address;
    let addend = relocation.addend;
    if let Data(size) = relocation.kind {
        if size < 4 {
            return None;
        }
        let size = usize::from(size);
        if size == 4 && i32::try_from(addend).is_err() {
            return None;
        }
        data[at..at + size].copy_from_slice(&addend.to_le_bytes()[..size]);
        let log_size = size.trailing_zeros();
        if let Some(minus) = &relocation.minus {
            let subtract = if arch == Arch::AArch64 { 1 } else { 5 };
            push(
                *symbols.get(minus.as_str())?,
                true,
                false,
                log_size,
                subtract,
            );
        }
        push(symbol, true, false, log_size, 0);
        return Some(());
    }
    if arch == Arch::AArch64 {
        let (kind, relative) = match relocation.kind {
            Branch26 => (2, true),
            Page => (3, true),
            PageOffset => (4, false),
            GotPage => (5, true),
            GotPageOffset => (6, false),
            TlvPage => (8, true),
            TlvPageOffset => (9, false),
            _ => return None,
        };
        if addend != 0 {
            if !matches!(relocation.kind, Branch26 | Page | PageOffset)
                || !(-(1 << 23)..1 << 23).contains(&addend)
            {
                return None;
            }
            push(addend as u32 & 0xff_ffff, false, false, 2, 10);
        }
        push(symbol, true, relative, 2, kind);
        return Some(());
    }
    let (kind, after) = match relocation.kind {
        // The types for operands that follow are only for plain symbols.
        Relative(after) if after == 0 || addend != 0 => (1, after),
        Relative(1) => (6, 1),
        Relative(2) => (7, 2),
        Relative(4) => (8, 4),
        Call => (2, 0),
        GotLoad(0) => (3, 0),
        GotReference(after) => (4, after),
        Tlv(after) => (9, after),
        _ => return None,
    };
    let stored = i32::try_from(addend - i64::from(after)).ok()?;
    data[at..at + 4].copy_from_slice(&stored.to_le_bytes());
    push(symbol, true, true, 2, kind);
    Some(())
}

pub(super) fn write(output: &Output, arch: Arch) -> Option<Vec<u8>> {
    // Sections without contents come last, in the file and in memory.
    let mut order: Vec<usize> = (0..output.sections.len()).collect();
    order.sort_by_key(|&index| is_zero_fill(output.sections[index].flags));
    let mut addresses = vec![0usize; order.len()];
    let mut number = vec![0u8; order.len()];
    let mut address = 0;
    let mut file_size = 0;
    for (at, &index) in order.iter().enumerate() {
        let section = &output.sections[index];
        address = usize::next_multiple_of(address, section.align);
        addresses[index] = address;
        number[index] = u8::try_from(at + 1).ok()?;
        address += section.size;
        if !is_zero_fill(section.flags) {
            file_size = address;
        }
    }
    let memory_size = address;

    // Local symbols come first, then definitions that others can see, then
    // undefined ones.
    let class = |index: usize| {
        let symbol = &output.symbols[index];
        match (symbol.place.is_some(), symbol.flags.global) {
            (true, false) => 0,
            (true, true) => 1,
            (false, _) => 2,
        }
    };
    let mut symbol_order: Vec<usize> = (0..output.symbols.len()).collect();
    symbol_order.sort_by_key(|&index| {
        (class(index), {
            // Undefined symbols are sorted by name, as in archives.
            (class(index) > 0).then(|| output.symbols[index].name.as_str())
        })
    });
    let count = |wanted| symbol_order.iter().filter(|&&i| class(i) == wanted).count() as u32;
    let (locals, defined, undefined) = (count(0), count(1), count(2));
    let numbers: HashMap<&str, u32> = symbol_order
        .iter()
        .enumerate()
        .map(|(at, &index)| (output.symbols[index].name.as_str(), at as u32))
        .collect();

    let mut contents = Vec::new();
    let mut tables: Vec<Vec<Entry>> = Vec::new();
    for &index in &order {
        let section = &output.sections[index];
        let mut data = section.data.clone();
        let mut entries = Vec::new();
        let mut relocations: Vec<&Relocation> = section.relocations.iter().collect();
        relocations.sort_by_key(|relocation| std::cmp::Reverse(relocation.address));
        for relocation in relocations {
            relocate(relocation, arch, &mut data, &numbers, &mut entries)?;
        }
        contents.push(data);
        tables.push(entries);
    }

    let commands_size = 72 + 80 * order.len() + 24 + 24 + 80;
    let data_start = usize::next_multiple_of(32 + commands_size, 16);
    let relocations_start = (data_start + file_size).next_multiple_of(8);
    let relocation_count: usize = tables.iter().map(Vec::len).sum();
    let symbols_start = relocations_start + relocation_count * 8;
    let strings_start = symbols_start + output.symbols.len() * 16;
    let mut strings = vec![0u8];
    u32::try_from(strings_start).ok()?;

    let mut w = Writer {
        out: Vec::with_capacity(strings_start + 4096),
    };
    w.u32(0xfeed_facf);
    let (cpu, subtype) = if arch == Arch::AArch64 {
        (0x0100_000c, 0)
    } else {
        (0x0100_0007, 3)
    };
    w.u32(cpu);
    w.u32(subtype);
    w.u32(1);
    w.u32(4);
    w.u32(commands_size as u32);
    w.u32(if output.subsections { 0x2000 } else { 0 });
    w.u32(0);

    w.u32(0x19);
    w.u32((72 + 80 * order.len()) as u32);
    w.name("");
    w.u64(0);
    w.u64(memory_size as u64);
    w.u64(data_start as u64);
    w.u64(file_size as u64);
    w.u32(7);
    w.u32(7);
    w.u32(order.len() as u32);
    w.u32(0);
    let mut table_at = relocations_start;
    for (&index, table) in order.iter().zip(&tables) {
        let section = &output.sections[index];
        w.name(&section.name);
        w.name(&section.segment);
        w.u64(addresses[index] as u64);
        w.u64(section.size as u64);
        w.u32(if is_zero_fill(section.flags) {
            0
        } else {
            (data_start + addresses[index]) as u32
        });
        w.u32(section.align.trailing_zeros());
        w.u32(if table.is_empty() { 0 } else { table_at as u32 });
        w.u32(table.len() as u32);
        w.u32(section.flags | if section.has_code { 0x400 } else { 0 });
        w.u32(0);
        w.u32(0);
        w.u32(0);
        table_at += table.len() * 8;
    }

    // The final link decides on the system version. A low one here keeps the
    // linker from warning that this object is too new.
    w.u32(0x32);
    w.u32(24);
    w.u32(1);
    w.u32(match arch {
        Arch::AArch64 => 11 << 16,
        _ => 10 << 16 | 13 << 8,
    });
    w.u32(0);
    w.u32(0);

    let mut entries = Vec::with_capacity(output.symbols.len());
    for &index in &symbol_order {
        let symbol = &output.symbols[index];
        let name = strings.len() as u32;
        strings.extend(symbol.name.as_bytes());
        strings.push(0);
        let flags = &symbol.flags;
        let mut description = 0u16;
        description |= if flags.keep { 0x20 } else { 0 };
        description |= if flags.alternate_entry { 0x200 } else { 0 };
        let (kind, section, value) = match (symbol.place, symbol.common) {
            (Some((section, offset)), _) => {
                description |= if flags.weak_definition { 0x80 } else { 0 };
                let kind = 0xe | u8::from(flags.global) | u8::from(flags.private) << 4;
                (kind, number[section], addresses[section] + offset)
            }
            (None, Some((size, log))) => {
                description |= (log as u16) << 8;
                (1 | u8::from(flags.private) << 4, 0, size)
            }
            (None, None) => {
                description |= if flags.weak_reference { 0x40 } else { 0 };
                (1, 0, 0)
            }
        };
        entries.push((name, kind, section, description, value as u64));
    }
    strings.resize(strings.len().next_multiple_of(8), 0);

    w.u32(2);
    w.u32(24);
    w.u32(symbols_start as u32);
    w.u32(entries.len() as u32);
    w.u32(strings_start as u32);
    w.u32(strings.len() as u32);

    w.u32(0xb);
    w.u32(80);
    for value in [0, locals, locals, defined, locals + defined, undefined] {
        w.u32(value);
    }
    for _ in 0..12 {
        w.u32(0);
    }

    for (&index, data) in order.iter().zip(&contents) {
        if is_zero_fill(output.sections[index].flags) {
            continue;
        }
        w.out.resize(data_start + addresses[index], 0);
        w.out.extend_from_slice(data);
    }
    w.align(8);
    w.out.resize(relocations_start, 0);
    for entry in tables.iter().flatten() {
        w.u32(entry.address);
        w.u32(
            entry.value
                | u32::from(entry.relative) << 24
                | entry.log_size << 25
                | u32::from(entry.external) << 27
                | entry.kind << 28,
        );
    }
    for (name, kind, section, description, value) in entries {
        w.u32(name);
        w.u8(kind);
        w.u8(section);
        w.u16(description);
        w.u64(value);
    }
    w.out.extend(strings);
    Some(w.out)
}
