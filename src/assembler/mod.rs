//! A built-in assembler for the text that the backends write.
//!
//! It knows the directives and instructions that the compiler emits and some
//! more that are common in inline assembly. Anything else is an error, for
//! which the caller has the host's assembler: input is never guessed at.

mod arm64;
mod expression;
mod macho;
mod x86;

use crate::target::{Arch, Target, TargetOs};
use expression::{integer, is_numeric_label, name_and_addend, split_operands, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

/// The input has something that this assembler does not support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unknown;

/// An instruction, split into its name and operands.
struct Line<'a> {
    mnemonic: &'a str,
    operands: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixupKind {
    /// The address of a symbol, before its use is known.
    Plain,
    Branch26,
    Branch19,
    Branch14,
    Address21,
    Page,
    PageOffset,
    GotPage,
    GotPageOffset,
    TlvPage,
    TlvPageOffset,
    TlsHigh,
    TlsLow,
    /// A 32-bit offset from the end of an x86 instruction, which is this many
    /// bytes after the field.
    Relative(u8),
    Call,
    GotLoad(u8),
    GotReference(u8),
    Tlv(u8),
    /// An address or a difference in this many bytes.
    Data(u8),
}

#[derive(Debug, Clone)]
struct Fixup {
    kind: FixupKind,
    name: String,
    addend: i64,
    /// Subtracted symbol.
    minus: Option<String>,
    /// Where the field starts within its instruction.
    at: usize,
}

impl Fixup {
    fn new(kind: FixupKind, name: &str, addend: i64) -> Self {
        Self {
            kind,
            name: name.to_string(),
            addend,
            minus: None,
            at: 0,
        }
    }
}

/// Bytes whose number depends on the layout.
#[derive(Debug, Clone)]
struct Variable {
    /// How much of the section's fixed contents come before.
    at: usize,
    size: usize,
    kind: VariableKind,
}

#[derive(Debug, Clone)]
enum VariableKind {
    Align {
        to: usize,
        most: usize,
    },
    /// An x86 jump, with its condition.
    Jump {
        condition: Option<u8>,
        name: String,
        addend: i64,
    },
}

/// A place in a section. Its address is known after layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    section: usize,
    at: usize,
    /// How many variable parts come before.
    variable: usize,
}

#[derive(Debug, Default)]
struct Section {
    segment: String,
    name: String,
    flags: u32,
    align: usize,
    /// Fixed contents, without the variable parts.
    data: Vec<u8>,
    /// Size of a section without contents.
    zero_size: usize,
    variable: Vec<Variable>,
    fixups: Vec<(Place, Fixup)>,
    has_code: bool,
}

#[derive(Debug)]
struct Relocation {
    address: usize,
    kind: FixupKind,
    symbol: String,
    addend: i64,
    minus: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct SymbolFlags {
    global: bool,
    private: bool,
    weak_definition: bool,
    weak_reference: bool,
    keep: bool,
    alternate_entry: bool,
}

#[derive(Default)]
struct Assembler {
    sections: Vec<Section>,
    current: usize,
    labels: HashMap<String, Place>,
    /// Defined labels, in order.
    order: Vec<String>,
    flags: HashMap<String, SymbolFlags>,
    /// Size and logarithm of the alignment.
    common: Vec<(String, usize, u32)>,
    aliases: Vec<(String, String)>,
    numeric: HashMap<String, usize>,
    subsections: bool,
}

/// Finished contents of a section.
struct Contents {
    segment: String,
    name: String,
    flags: u32,
    align: usize,
    data: Vec<u8>,
    size: usize,
    relocations: Vec<Relocation>,
    has_code: bool,
}

struct Symbol {
    name: String,
    /// Section and offset.
    place: Option<(usize, usize)>,
    common: Option<(usize, u32)>,
    flags: SymbolFlags,
}

struct Output {
    sections: Vec<Contents>,
    symbols: Vec<Symbol>,
    subsections: bool,
}

/// Whether the built-in assembler can write objects for a target.
pub fn supports(target: &Target) -> bool {
    target.os == TargetOs::MacOs && matches!(target.arch, Arch::AArch64 | Arch::X86_64)
}

/// Assembles compiler output. The error names the first unsupported line.
pub fn assemble(text: &str, target: &Target) -> Result<Vec<u8>, String> {
    if !supports(target) {
        return Err("unsupported object format".to_string());
    }
    let mut assembler = Assembler::default();
    assembler.section("__TEXT", "__text", 0x8000_0000);
    for (number, line) in text.lines().enumerate() {
        assembler
            .line(line, target)
            .map_err(|Unknown| format!("line {}: {}", number + 1, line.trim()))?;
    }
    let output = assembler.finish(target.arch)?;
    macho::write(&output, target.arch).ok_or_else(|| "the object is too large".to_string())
}

/// Whether a label does not become a symbol.
fn is_temporary(name: &str) -> bool {
    name.starts_with('L') || name.starts_with(|c: char| c.is_ascii_digit())
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '$') || !c.is_ascii()
}

/// The parts of a line that separate statements and start comments, outside
/// of strings.
fn statements(line: &str, arch: Arch) -> Result<Vec<&str>, Unknown> {
    let x86 = arch.is_x86();
    let bytes = line.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if quoted => at += 1,
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'/' if bytes.get(at + 1) == Some(&b'*') => return Err(Unknown),
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                parts.push(&line[start..at]);
                return Ok(parts);
            }
            b'#' if x86 || line[..at].trim().is_empty() => {
                parts.push(&line[start..at]);
                return Ok(parts);
            }
            b';' if x86 => {
                parts.push(&line[start..at]);
                start = at + 1;
            }
            b';' => {
                parts.push(&line[start..at]);
                return Ok(parts);
            }
            b'%' if !x86 && bytes.get(at + 1) == Some(&b'%') => return Err(Unknown),
            _ => {}
        }
        at += 1;
    }
    if quoted {
        return Err(Unknown);
    }
    parts.push(&line[start..]);
    Ok(parts)
}

fn unquote(text: &str) -> Result<Vec<u8>, Unknown> {
    let inside = text
        .trim()
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .ok_or(Unknown)?
        .as_bytes();
    let mut out = Vec::with_capacity(inside.len() + 1);
    let mut at = 0;
    while at < inside.len() {
        let byte = inside[at];
        at += 1;
        if byte == b'"' {
            return Err(Unknown);
        }
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let escape = *inside.get(at).ok_or(Unknown)?;
        at += 1;
        out.push(match escape {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'b' => 8,
            b'f' => 12,
            b'\\' | b'"' => escape,
            b'0'..=b'7' => {
                let mut value = u32::from(escape - b'0');
                for _ in 0..2 {
                    match inside.get(at) {
                        Some(digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            at += 1;
                        }
                        _ => break,
                    }
                }
                u8::try_from(value).map_err(|_| Unknown)?
            }
            _ => return Err(Unknown),
        });
    }
    Ok(out)
}

impl Assembler {
    fn section(&mut self, segment: &str, name: &str, flags: u32) {
        let found = self
            .sections
            .iter()
            .position(|section| section.segment == segment && section.name == name);
        self.current = found.unwrap_or_else(|| {
            self.sections.push(Section {
                segment: segment.to_string(),
                name: name.to_string(),
                flags,
                align: 1,
                ..Section::default()
            });
            self.sections.len() - 1
        });
    }

    fn here(&self) -> Place {
        let section = &self.sections[self.current];
        Place {
            section: self.current,
            at: if self.is_zero_fill() {
                section.zero_size
            } else {
                section.data.len()
            },
            variable: section.variable.len(),
        }
    }

    fn is_zero_fill(&self) -> bool {
        macho::is_zero_fill(self.sections[self.current].flags)
    }

    fn define(&mut self, name: &str, place: Place) -> Result<(), Unknown> {
        if self.labels.insert(name.to_string(), place).is_some() {
            return Err(Unknown);
        }
        self.order.push(name.to_string());
        Ok(())
    }

    /// Names a use of `1b` or `1f` after the definition it means.
    fn resolve_numeric(&self, name: &str) -> String {
        if !is_numeric_label(name) {
            return name.to_string();
        }
        let (digits, direction) = name.split_at(name.len() - 1);
        let seen = self.numeric.get(digits).copied().unwrap_or(0);
        // A use before any definition names one that never exists.
        let which = if direction == "f" { seen + 1 } else { seen };
        format!("{digits}@{which}")
    }

    fn line(&mut self, line: &str, target: &Target) -> Result<(), Unknown> {
        for statement in statements(line, target.arch)? {
            self.statement(statement.trim(), target)?;
        }
        Ok(())
    }

    fn statement(&mut self, mut text: &str, target: &Target) -> Result<(), Unknown> {
        loop {
            let end = text.find(|c| !is_name_char(c)).unwrap_or(text.len());
            if end == 0 || text.as_bytes().get(end) != Some(&b':') {
                break;
            }
            let name = &text[..end];
            if name.bytes().all(|byte| byte.is_ascii_digit()) {
                let seen = self.numeric.entry(name.to_string()).or_default();
                *seen += 1;
                let name = format!("{name}@{seen}");
                self.define(&name, self.here())?;
            } else {
                self.define(name, self.here())?;
            }
            text = text[end + 1..].trim_start();
        }
        if text.is_empty() {
            return Ok(());
        }
        let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let rest = rest.trim();
        if name.starts_with('.') {
            return self.directive(name, rest, target);
        }
        self.instruction(name, rest, target.arch)
    }

    fn instruction(&mut self, mnemonic: &str, operands: &str, arch: Arch) -> Result<(), Unknown> {
        if self.is_zero_fill() {
            return Err(Unknown);
        }
        let place = self.here();
        let line = Line { mnemonic, operands };
        let mut fixups = Vec::new();
        if arch == Arch::AArch64 {
            let code = arm64::encode(&line, &mut fixups)?;
            self.sections[self.current].data.extend(code.to_le_bytes());
        } else {
            let mut code = Vec::with_capacity(16);
            match x86::encode(&line, &mut code, &mut fixups)? {
                Some((condition, name, addend)) => {
                    let name = self.resolve_numeric(&name);
                    let section = &mut self.sections[self.current];
                    section.variable.push(Variable {
                        at: section.data.len(),
                        size: 2,
                        kind: VariableKind::Jump {
                            condition,
                            name,
                            addend,
                        },
                    });
                }
                None => self.sections[self.current].data.extend(code),
            }
        }
        for mut fixup in fixups {
            fixup.name = self.resolve_numeric(&fixup.name);
            let place = Place {
                at: place.at + fixup.at,
                ..place
            };
            self.sections[self.current].fixups.push((place, fixup));
        }
        self.sections[self.current].has_code = true;
        Ok(())
    }

    fn data(&mut self, bytes: &[u8]) -> Result<(), Unknown> {
        if self.is_zero_fill() {
            return Err(Unknown);
        }
        self.sections[self.current].data.extend_from_slice(bytes);
        Ok(())
    }

    fn values(&mut self, size: u8, operands: &str) -> Result<(), Unknown> {
        for text in split_operands(operands) {
            let mut fixup = None;
            let value = match expression::parse(text).ok_or(Unknown)? {
                Value::Constant(value) => value,
                Value::Symbol {
                    name,
                    minus,
                    addend,
                } => {
                    let mut wanted =
                        Fixup::new(FixupKind::Data(size), &self.resolve_numeric(&name), addend);
                    wanted.minus = minus.map(|name| self.resolve_numeric(&name));
                    fixup = Some(wanted);
                    0
                }
            };
            let bits = u32::from(size) * 8;
            let fits = bits == 64 || (-(1i64 << (bits - 1))..1i64 << bits).contains(&value);
            if !fits {
                return Err(Unknown);
            }
            let place = self.here();
            self.data(&value.to_le_bytes()[..usize::from(size)])?;
            if let Some(fixup) = fixup {
                self.sections[self.current].fixups.push((place, fixup));
            }
        }
        Ok(())
    }

    fn align(&mut self, to: usize, most: Option<usize>) -> Result<(), Unknown> {
        if !to.is_power_of_two() || to > 1 << 15 {
            return Err(Unknown);
        }
        let zero_fill = self.is_zero_fill();
        let section = &mut self.sections[self.current];
        section.align = section.align.max(to);
        if zero_fill {
            section.zero_size = section.zero_size.next_multiple_of(to);
        } else if to > 1 {
            section.variable.push(Variable {
                at: section.data.len(),
                size: 0,
                kind: VariableKind::Align {
                    to,
                    most: most.unwrap_or(to),
                },
            });
        }
        Ok(())
    }

    fn reserve(
        &mut self,
        segment: &str,
        name: &str,
        flags: u32,
        symbol: &str,
        size: usize,
        log: u32,
    ) -> Result<(), Unknown> {
        let previous = self.current;
        self.section(segment, name, flags);
        if !self.is_zero_fill() || log > 15 {
            return Err(Unknown);
        }
        self.align(1 << log, None)?;
        let place = Place {
            section: self.current,
            at: self.sections[self.current].zero_size,
            variable: 0,
        };
        self.sections[self.current].zero_size += size;
        self.current = previous;
        self.define(symbol, place)
    }

    fn mark(&mut self, names: &str, set: impl Fn(&mut SymbolFlags)) -> Result<(), Unknown> {
        for name in split_operands(names) {
            if name.is_empty() || !name.chars().all(is_name_char) || is_temporary(name) {
                return Err(Unknown);
            }
            set(self.flags.entry(name.to_string()).or_default());
        }
        Ok(())
    }

    fn directive(&mut self, name: &str, rest: &str, target: &Target) -> Result<(), Unknown> {
        let number = |text: &str| {
            integer(text)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(Unknown)
        };
        match name {
            ".text" => self.section("__TEXT", "__text", 0x8000_0000),
            ".data" => self.section("__DATA", "__data", 0),
            ".bss" => self.section("__DATA", "__bss", macho::ZERO_FILL),
            ".section" => {
                let parts = split_operands(rest);
                let [segment, name, attributes @ ..] = parts.as_slice() else {
                    return Err(Unknown);
                };
                let flags = macho::section_flags(segment, name, attributes).ok_or(Unknown)?;
                self.section(segment, name, flags);
            }
            ".zerofill" => {
                let parts = split_operands(rest);
                let [segment, name, symbol, size, log] = parts.as_slice() else {
                    return Err(Unknown);
                };
                let log = u32::try_from(number(log)?).map_err(|_| Unknown)?;
                self.reserve(segment, name, macho::ZERO_FILL, symbol, number(size)?, log)?;
            }
            ".comm" => {
                let parts = split_operands(rest);
                let (symbol, size, log) = match parts.as_slice() {
                    [symbol, size] => (symbol, size, 0),
                    [symbol, size, log] => (symbol, size, number(log)?),
                    _ => return Err(Unknown),
                };
                if log > 15 {
                    return Err(Unknown);
                }
                self.common
                    .push((symbol.to_string(), number(size)?, log as u32));
            }
            ".globl" | ".global" => self.mark(rest, |flags| flags.global = true)?,
            ".private_extern" => self.mark(rest, |flags| {
                flags.global = true;
                flags.private = true;
            })?,
            ".weak_definition" => self.mark(rest, |flags| flags.weak_definition = true)?,
            ".weak_reference" => self.mark(rest, |flags| flags.weak_reference = true)?,
            ".no_dead_strip" => self.mark(rest, |flags| flags.keep = true)?,
            ".alt_entry" => self.mark(rest, |flags| flags.alternate_entry = true)?,
            ".byte" => self.values(1, rest)?,
            ".short" | ".value" | ".2byte" | ".hword" => self.values(2, rest)?,
            ".long" | ".int" | ".4byte" | ".word" if name != ".word" || !target.arch.is_x86() => {
                self.values(4, rest)?
            }
            ".inst" if target.arch == Arch::AArch64 => {
                self.values(4, rest)?;
                self.sections[self.current].has_code = true;
            }
            ".quad" | ".8byte" | ".xword" => self.values(8, rest)?,
            ".ascii" | ".asciz" | ".string" => {
                for text in split_operands(rest) {
                    let mut bytes = unquote(text)?;
                    if name != ".ascii" {
                        bytes.push(0);
                    }
                    self.data(&bytes)?;
                }
            }
            ".zero" | ".space" | ".skip" => {
                let count = number(rest)?;
                if self.is_zero_fill() {
                    self.sections[self.current].zero_size += count;
                } else {
                    self.data(&vec![0; count])?;
                }
            }
            ".balign" => self.align(number(rest)?, None)?,
            ".p2align" | ".align" => {
                let log = number(rest)?;
                if log > 15 {
                    return Err(Unknown);
                }
                self.align(1 << log, None)?;
            }
            ".set" => {
                let parts = split_operands(rest);
                let [name, value] = parts.as_slice() else {
                    return Err(Unknown);
                };
                if !value.chars().all(is_name_char) || is_temporary(name) {
                    return Err(Unknown);
                }
                self.aliases.push((name.to_string(), value.to_string()));
            }
            ".incbin" => {
                let path = String::from_utf8(unquote(rest)?).map_err(|_| Unknown)?;
                let bytes = std::fs::read(path).map_err(|_| Unknown)?;
                self.data(&bytes)?;
            }
            ".subsections_via_symbols" => self.subsections = true,
            // All supported instructions are always available.
            ".arch_extension" => {}
            _ => return Err(Unknown),
        }
        Ok(())
    }

    /// Finds sizes for the variable parts of a section. Jumps only grow, so
    /// this ends.
    fn lay_out(&mut self, index: usize, arch: Arch) {
        let is_symbol = |name: &str| arch == Arch::X86_64 && !is_temporary(name);
        loop {
            let section = &self.sections[index];
            // Address where each variable part ends.
            let mut added = Vec::with_capacity(section.variable.len() + 1);
            added.push(0);
            let mut sizes = Vec::with_capacity(section.variable.len());
            let mut total = 0;
            for part in &section.variable {
                let size = match part.kind {
                    VariableKind::Align { to, most } => {
                        let at = part.at + total;
                        let size = at.next_multiple_of(to) - at;
                        if size > most {
                            0
                        } else {
                            size
                        }
                    }
                    VariableKind::Jump { .. } => part.size,
                };
                sizes.push(size);
                total += size;
                added.push(total);
            }
            let mut grown = false;
            for (at, part) in section.variable.iter().enumerate() {
                let VariableKind::Jump {
                    condition,
                    name,
                    addend,
                } = &part.kind
                else {
                    continue;
                };
                if part.size != 2 {
                    continue;
                }
                let near = self
                    .labels
                    .get(name)
                    .filter(|place| place.section == index && !is_symbol(name));
                let fits = near.is_some_and(|place| {
                    let to = (place.at + added[place.variable]) as i64 + addend;
                    let from = (part.at + added[at + 1]) as i64;
                    i8::try_from(to - from).is_ok()
                });
                if !fits {
                    sizes[at] = if condition.is_some() { 6 } else { 5 };
                    grown = true;
                }
            }
            for (part, size) in self.sections[index].variable.iter_mut().zip(sizes) {
                part.size = size;
            }
            if !grown {
                return;
            }
        }
    }

    fn finish(mut self, arch: Arch) -> Result<Output, String> {
        for (name, target) in std::mem::take(&mut self.aliases) {
            let place = *self
                .labels
                .get(&target)
                .ok_or_else(|| format!("alias of undefined '{target}'"))?;
            self.define(&name, place)
                .map_err(|Unknown| format!("'{name}' is defined twice"))?;
        }
        for index in 0..self.sections.len() {
            self.lay_out(index, arch);
        }
        // How much the variable parts add before each of them.
        let added: Vec<Vec<usize>> = self
            .sections
            .iter()
            .map(|section| {
                let mut total = 0;
                std::iter::once(0)
                    .chain(section.variable.iter().map(|part| {
                        total += part.size;
                        total
                    }))
                    .collect()
            })
            .collect();
        let address = |place: &Place| place.at + added[place.section][place.variable];
        // Symbols of each section by address, to name places between them.
        let mut atoms: Vec<Vec<(usize, &str)>> = vec![Vec::new(); self.sections.len()];
        for name in &self.order {
            let alternate = self.flags.get(name).is_some_and(|f| f.alternate_entry);
            if !is_temporary(name) && !alternate {
                let place = &self.labels[name];
                atoms[place.section].push((address(place), name));
            }
        }
        for atoms in &mut atoms {
            atoms.sort_by_key(|(at, _)| *at);
        }
        let atom = |section: usize, at: usize| {
            let end = atoms[section].partition_point(|(start, _)| *start <= at);
            end.checked_sub(1).map(|index| atoms[section][index])
        };
        let mut published: BTreeSet<String> = BTreeSet::new();
        let mut undefined: Vec<String> = Vec::new();
        let mut mentioned: HashSet<String> = HashSet::new();
        // The symbol and offset that stand for a name.
        let mut stand_in = |name: &str, addend: i64| -> Result<(String, i64), String> {
            if !is_temporary(name) {
                if !self.labels.contains_key(name) && mentioned.insert(name.to_string()) {
                    undefined.push(name.to_string());
                }
                return Ok((name.to_string(), addend));
            }
            let place = self
                .labels
                .get(name)
                .ok_or_else(|| format!("undefined label '{name}'"))?;
            let at = address(place);
            if !macho::is_literal(self.sections[place.section].flags) {
                if let Some((start, symbol)) = atom(place.section, at) {
                    return Ok((symbol.to_string(), addend + (at - start) as i64));
                }
            }
            published.insert(name.to_string());
            Ok((name.to_string(), addend))
        };

        let mut contents = Vec::with_capacity(self.sections.len());
        for (index, section) in self.sections.iter().enumerate() {
            let mut data =
                Vec::with_capacity(section.data.len() + added[index].last().unwrap_or(&0));
            let mut relocations = Vec::new();
            let mut done = 0;
            for (at, part) in section.variable.iter().enumerate() {
                data.extend_from_slice(&section.data[done..part.at]);
                done = part.at;
                match &part.kind {
                    VariableKind::Align { .. } => {
                        if section.flags & 0x8000_0000 != 0 || section.has_code {
                            if arch == Arch::AArch64 {
                                if part.size % 4 != 0 {
                                    return Err("misaligned code".to_string());
                                }
                                for _ in 0..part.size / 4 {
                                    data.extend(0xd503_201fu32.to_le_bytes());
                                }
                            } else {
                                x86::fill(&mut data, part.size);
                            }
                        } else {
                            data.resize(data.len() + part.size, 0);
                        }
                    }
                    VariableKind::Jump {
                        condition,
                        name,
                        addend,
                    } => {
                        let end = part.at + added[index][at + 1];
                        let known = self
                            .labels
                            .get(name)
                            .filter(|place| place.section == index && is_temporary(name));
                        let distance =
                            known.map(|place| address(place) as i64 + addend - end as i64);
                        if part.size == 2 {
                            data.push(condition.map_or(0xeb, |c| 0x70 | c));
                            data.push(distance.unwrap_or(0) as u8);
                            continue;
                        }
                        match condition {
                            Some(condition) => data.extend([0x0f, 0x80 | condition]),
                            None => data.push(0xe9),
                        }
                        let field = data.len();
                        let value = match distance {
                            Some(distance) => i32::try_from(distance)
                                .map_err(|_| "jump out of range".to_string())?,
                            None => {
                                let (symbol, addend) = stand_in(name, *addend)?;
                                relocations.push(Relocation {
                                    address: field,
                                    kind: FixupKind::Call,
                                    symbol,
                                    addend,
                                    minus: None,
                                });
                                0
                            }
                        };
                        data.extend(value.to_le_bytes());
                    }
                }
            }
            data.extend_from_slice(&section.data[done..]);
            for (place, fixup) in &section.fixups {
                let at = address(place);
                let target = self.labels.get(&fixup.name);
                // A symbol in the same part of the section cannot move away.
                let is_near = |target: &&Place| {
                    is_temporary(&fixup.name)
                        || (!self
                            .flags
                            .get(&fixup.name)
                            .is_some_and(|flags| flags.weak_definition)
                            && atom(index, at) == atom(index, address(target)))
                };
                let near = target
                    .filter(|target| target.section == index)
                    .filter(is_near)
                    .map(|target| address(target) as i64 + fixup.addend);
                if let Some(minus) = &fixup.minus {
                    let other = self
                        .labels
                        .get(minus)
                        .ok_or_else(|| format!("difference with undefined '{minus}'"))?;
                    let same = target.filter(|target| {
                        target.section == other.section
                            && (*target == other
                                || atom(target.section, address(target))
                                    == atom(other.section, address(other)))
                    });
                    if let Some(target) = same {
                        let value = address(target) as i64 - address(other) as i64 + fixup.addend;
                        put(&mut data, at, fixup.kind, value)?;
                        continue;
                    }
                    let (symbol, addend) = stand_in(&fixup.name, fixup.addend)?;
                    let (minus, less) = stand_in(minus, 0)?;
                    relocations.push(Relocation {
                        address: at,
                        kind: fixup.kind,
                        symbol,
                        addend: addend - less,
                        minus: Some(minus),
                    });
                    continue;
                }
                let resolved = match (fixup.kind, near) {
                    (
                        FixupKind::Branch26
                        | FixupKind::Branch19
                        | FixupKind::Branch14
                        | FixupKind::Address21,
                        Some(to),
                    ) => Some(to - at as i64),
                    (FixupKind::Relative(after), Some(to)) => {
                        Some(to - (at as i64 + 4 + i64::from(after)))
                    }
                    (FixupKind::Call, Some(to)) => Some(to - (at as i64 + 4)),
                    _ => None,
                };
                if let Some(value) = resolved {
                    put(&mut data, at, fixup.kind, value)?;
                    continue;
                }
                let (symbol, addend) = stand_in(&fixup.name, fixup.addend)?;
                relocations.push(Relocation {
                    address: at,
                    kind: fixup.kind,
                    symbol,
                    addend,
                    minus: None,
                });
            }
            let size = if macho::is_zero_fill(section.flags) {
                section.zero_size
            } else {
                data.len()
            };
            contents.push(Contents {
                segment: section.segment.clone(),
                name: section.name.clone(),
                flags: section.flags,
                align: section.align,
                data,
                size,
                relocations,
                has_code: section.has_code,
            });
        }

        let mut symbols = Vec::new();
        for name in &self.order {
            if is_temporary(name) && !published.contains(name) {
                continue;
            }
            let place = &self.labels[name];
            symbols.push(Symbol {
                name: name.clone(),
                place: Some((place.section, address(place))),
                common: None,
                flags: self.flags.get(name).cloned().unwrap_or_default(),
            });
        }
        let mut common_names = HashSet::new();
        for (name, size, log) in &self.common {
            if self.labels.contains_key(name) || !common_names.insert(name) {
                return Err(format!("'{name}' is defined twice"));
            }
            symbols.push(Symbol {
                name: name.clone(),
                place: None,
                common: Some((*size, *log)),
                flags: self.flags.get(name).cloned().unwrap_or_default(),
            });
        }
        for name in undefined {
            if !common_names.contains(&name) {
                symbols.push(Symbol {
                    flags: self.flags.get(&name).cloned().unwrap_or_default(),
                    name,
                    place: None,
                    common: None,
                });
            }
        }
        Ok(Output {
            sections: contents,
            symbols,
            subsections: self.subsections,
        })
    }
}

/// Writes the value of a resolved field.
fn put(data: &mut [u8], at: usize, kind: FixupKind, value: i64) -> Result<(), String> {
    let field = |bits: u32, shift: u32| {
        let scaled = value >> 2;
        let in_range =
            value & 3 == 0 && (-(1i64 << (bits - 1))..1i64 << (bits - 1)).contains(&scaled);
        in_range
            .then(|| (scaled as u32 & ((1 << bits) - 1)) << shift)
            .ok_or_else(|| "branch out of range".to_string())
    };
    let bits = match kind {
        FixupKind::Branch26 => field(26, 0)?,
        FixupKind::Branch19 => field(19, 5)?,
        FixupKind::Branch14 => field(14, 5)?,
        FixupKind::Address21 => {
            if !(-(1i64 << 20)..1i64 << 20).contains(&value) {
                return Err("address out of range".to_string());
            }
            (value as u32 & 3) << 29 | (value as u32 >> 2 & 0x7_ffff) << 5
        }
        FixupKind::Relative(_) | FixupKind::Call => {
            let value = i32::try_from(value).map_err(|_| "offset out of range".to_string())?;
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
            return Ok(());
        }
        FixupKind::Data(size) => {
            let bits = u32::from(size) * 8;
            if bits < 64 && !(-(1i64 << (bits - 1))..1i64 << bits).contains(&value) {
                return Err("value out of range".to_string());
            }
            let size = usize::from(size);
            data[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
            return Ok(());
        }
        _ => return Err("unexpected field".to_string()),
    };
    let old = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    data[at..at + 4].copy_from_slice(&(old | bits).to_le_bytes());
    Ok(())
}
