//! AArch64 instruction encoding.

use super::{Fixup, FixupKind, Line, Unknown};

type Encoded = Result<u32, Unknown>;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Arrangement {
    B8,
    B16,
    H4,
    H8,
    S2,
    S4,
    D1,
    D2,
    Q1,
}

impl Arrangement {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "8b" => Self::B8,
            "16b" => Self::B16,
            "4h" => Self::H4,
            "8h" => Self::H8,
            "2s" => Self::S2,
            "4s" => Self::S4,
            "1d" => Self::D1,
            "2d" => Self::D2,
            "1q" => Self::Q1,
            _ => return None,
        })
    }

    /// Whether all 128 bits are used.
    fn q(self) -> u32 {
        u32::from(matches!(
            self,
            Self::B16 | Self::H8 | Self::S4 | Self::D2 | Self::Q1
        ))
    }

    fn size(self) -> u32 {
        match self {
            Self::B8 | Self::B16 => 0,
            Self::H4 | Self::H8 => 1,
            Self::S2 | Self::S4 => 2,
            Self::D1 | Self::D2 => 3,
            Self::Q1 => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Offset {
    None,
    Imm(i64),
    Symbol(FixupKind, String, i64),
    /// Register, extension and shift, if written.
    Reg(u32, u32, Option<u32>),
}

#[derive(Debug, Clone, PartialEq)]
enum Operand {
    Gpr {
        n: u32,
        x: bool,
        sp: bool,
    },
    /// Scalar register; the size is the logarithm of its bytes.
    Fp {
        n: u32,
        size: u32,
    },
    Vector(u32, Arrangement),
    Lane {
        n: u32,
        size: u32,
        index: u32,
    },
    List {
        first: u32,
        count: u32,
        arrangement: Arrangement,
    },
    Imm(i64),
    Float(f64),
    /// `lsl #3`, `sxtw`
    Modifier(&'static str, Option<u32>),
    Memory {
        base: u32,
        offset: Offset,
        pre: bool,
    },
    Name(String),
    Symbol(FixupKind, String, i64),
}

use Operand::*;

const MODIFIERS: [&str; 13] = [
    "lsl", "lsr", "asr", "ror", "uxtb", "uxth", "uxtw", "uxtx", "sxtb", "sxth", "sxtw", "sxtx",
    "msl",
];

fn extension(name: &str) -> Result<u32, Unknown> {
    Ok(match name {
        "uxtb" => 0,
        "uxth" => 1,
        "uxtw" => 2,
        "uxtx" | "lsl" => 3,
        "sxtb" => 4,
        "sxth" => 5,
        "sxtw" => 6,
        "sxtx" => 7,
        _ => return Err(Unknown),
    })
}

fn number(text: &str) -> Option<u32> {
    if text.is_empty() || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok().filter(|n| *n < 32)
}

fn gpr(text: &str) -> Option<Operand> {
    let (n, x, sp) = match text {
        "sp" => (31, true, true),
        "wsp" => (31, false, true),
        "xzr" => (31, true, false),
        "wzr" => (31, false, false),
        "lr" => (30, true, false),
        "fp" => (29, true, false),
        _ => {
            let x = text.starts_with('x');
            if !x && !text.starts_with('w') {
                return None;
            }
            (number(&text[1..]).filter(|n| *n < 31)?, x, false)
        }
    };
    Some(Gpr { n, x, sp })
}

fn vector(text: &str) -> Option<(u32, Arrangement)> {
    let (n, arrangement) = text.strip_prefix('v')?.split_once('.')?;
    Some((number(n)?, Arrangement::parse(arrangement)?))
}

fn symbol(text: &str) -> Option<(FixupKind, String, i64)> {
    use FixupKind::*;
    if let Some(rest) = text.strip_prefix(':') {
        let (modifier, rest) = rest.split_once(':')?;
        let (name, addend) = super::name_and_addend(rest)?;
        let kind = match modifier {
            "lo12" => PageOffset,
            "got" => GotPage,
            "got_lo12" => GotPageOffset,
            "tprel_hi12" => TlsHigh,
            "tprel_lo12_nc" => TlsLow,
            _ => return None,
        };
        return Some((kind, name, addend));
    }
    let Some((name, modifier)) = text.split_once('@') else {
        let (name, addend) = super::name_and_addend(text)?;
        return Some((Plain, name, addend));
    };
    let (modifier, after) = match modifier.find(['+', '-']) {
        Some(at) => (&modifier[..at], super::integer(&modifier[at..])?),
        None => (modifier, 0),
    };
    let (name, addend) = super::name_and_addend(name)?;
    let kind = match modifier {
        "PAGE" => Page,
        "PAGEOFF" => PageOffset,
        "GOTPAGE" => GotPage,
        "GOTPAGEOFF" => GotPageOffset,
        "TLVPPAGE" => TlvPage,
        "TLVPPAGEOFF" => TlvPageOffset,
        _ => return None,
    };
    Some((kind, name, addend + after))
}

fn modifier(text: &str) -> Option<Operand> {
    let (name, amount) = match text.split_once(char::is_whitespace) {
        Some((name, amount)) => (name, Some(amount.trim())),
        None => (text, None),
    };
    let name = MODIFIERS.iter().find(|m| **m == name)?;
    let amount = match amount {
        Some(amount) => {
            let amount = amount.strip_prefix('#').unwrap_or(amount);
            Some(u32::try_from(super::integer(amount)?).ok()?)
        }
        None => None,
    };
    Some(Modifier(name, amount))
}

fn memory(text: &str) -> Option<Operand> {
    let (inside, pre) = match text.strip_suffix('!') {
        Some(text) => (text, true),
        None => (text, false),
    };
    let inside = inside.strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inside.split(',').map(str::trim);
    let Gpr {
        n: base, x: true, ..
    } = gpr(parts.next()?)?
    else {
        return None;
    };
    let offset = match (parts.next(), parts.next()) {
        (None, _) => Offset::None,
        (Some(offset), extend) => {
            if let Some(Gpr { n, x, sp: false }) = gpr(offset) {
                let (option, amount) = match extend {
                    Some(extend) => match modifier(extend)? {
                        Modifier(name, amount) => (extension(name).ok()?, amount),
                        _ => return None,
                    },
                    None => (3, None),
                };
                if x != (option & 1 == 1) {
                    return None;
                }
                Offset::Reg(n, option, amount)
            } else if extend.is_some() {
                return None;
            } else if let Some(value) = offset.strip_prefix('#') {
                match super::integer(value) {
                    Some(value) => Offset::Imm(value),
                    None => {
                        let (kind, name, addend) = symbol(value)?;
                        Offset::Symbol(kind, name, addend)
                    }
                }
            } else if let Some(value) = super::integer(offset) {
                Offset::Imm(value)
            } else {
                let (kind, name, addend) = symbol(offset)?;
                Offset::Symbol(kind, name, addend)
            }
        }
    };
    if parts.next().is_some() {
        return None;
    }
    Some(Memory { base, offset, pre })
}

fn list(text: &str) -> Option<Operand> {
    let inside = text.strip_prefix('{')?.strip_suffix('}')?;
    let mut registers = Vec::new();
    for part in inside.split(',') {
        match part.split_once('-') {
            Some((from, to)) => {
                let ((from, a), (to, b)) = (vector(from.trim())?, vector(to.trim())?);
                if a != b {
                    return None;
                }
                let count = (to + 32 - from) % 32 + 1;
                registers.extend((0..count).map(|i| ((from + i) % 32, a)));
            }
            None => registers.push(vector(part.trim())?),
        }
    }
    let (first, arrangement) = *registers.first()?;
    let consecutive = registers
        .iter()
        .enumerate()
        .all(|(i, (n, a))| *n == (first + i as u32) % 32 && *a == arrangement);
    (consecutive && registers.len() <= 4).then_some(List {
        first,
        count: registers.len() as u32,
        arrangement,
    })
}

fn operand(text: &str) -> Option<Operand> {
    if let Some(register) = gpr(text) {
        return Some(register);
    }
    match text.as_bytes().first()? {
        b'[' => return memory(text),
        b'{' => return list(text),
        b'#' => {
            let text = &text[1..];
            if let Some(value) = super::integer(text) {
                return Some(Imm(value));
            }
            if text.starts_with(':') || text.contains('@') {
                let (kind, name, addend) = symbol(text)?;
                return Some(Symbol(kind, name, addend));
            }
            return text.parse().ok().map(Float);
        }
        b'v' => {
            if let Some((n, arrangement)) = vector(text) {
                return Some(Vector(n, arrangement));
            }
            if let Some((register, index)) = text.split_once('[') {
                let (n, size) = register[1..].split_once('.')?;
                let size = ["b", "h", "s", "d"].iter().position(|s| *s == size)?;
                let index = index.strip_suffix(']')?.parse().ok()?;
                return ((index as usize) < 16 >> size).then_some(Lane {
                    n: number(n)?,
                    size: size as u32,
                    index,
                });
            }
        }
        first @ (b'b' | b'h' | b's' | b'd' | b'q') => {
            if let Some(n) = number(&text[1..]) {
                let size = b"bhsdq".iter().position(|c| c == first)? as u32;
                return Some(Fp { n, size });
            }
        }
        _ => {}
    }
    if let Some(modifier) = modifier(text) {
        return Some(modifier);
    }
    if let Some(value) = super::integer(text) {
        return Some(Imm(value));
    }
    if text.contains(['@', ':', '+'])
        || text.starts_with(['_', 'L', '.'])
        || super::is_numeric_label(text)
    {
        let (kind, name, addend) = symbol(text)?;
        return Some(Symbol(kind, name, addend));
    }
    Some(Name(text.to_string()))
}

fn condition(name: &str) -> Result<u32, Unknown> {
    Ok(match name {
        "eq" => 0,
        "ne" => 1,
        "hs" | "cs" => 2,
        "lo" | "cc" => 3,
        "mi" => 4,
        "pl" => 5,
        "vs" => 6,
        "vc" => 7,
        "hi" => 8,
        "ls" => 9,
        "ge" => 10,
        "lt" => 11,
        "gt" => 12,
        "le" => 13,
        "al" => 14,
        _ => return Err(Unknown),
    })
}

/// The `N:immr:imms` field for a logical immediate.
fn bitmask(value: u64, x: bool) -> Option<u32> {
    let value = if x {
        value
    } else {
        let low = value & 0xffff_ffff;
        low | low << 32
    };
    if value == 0 || value == u64::MAX {
        return None;
    }
    let mut size = 64;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half) - 1;
        if value & mask != value >> half & mask {
            break;
        }
        size = half;
    }
    let mask = if size == 64 {
        u64::MAX
    } else {
        (1 << size) - 1
    };
    let element = value & mask;
    let ones = element.count_ones();
    // Rotate so that the ones end up at the bottom.
    let rotate = |by: u32| {
        if by == 0 {
            element
        } else {
            (element >> by | element << (size - by)) & mask
        }
    };
    let run = (1u64 << ones) - 1;
    let start = (0..size).find(|&by| rotate(by) == run)?;
    let immr = (size - start) % size;
    let imms = (!(size * 2 - 1) & 0x3f) | (ones - 1);
    let n = u32::from(size == 64);
    Some(n << 12 | immr << 6 | imms)
}

fn float_immediate(value: f64) -> Option<u32> {
    let bits = value.to_bits();
    if bits & 0xffff_ffff_ffff != 0 {
        return None;
    }
    let exponent = bits >> 54 & 0x1ff;
    if exponent != 0x100 && exponent != 0x0ff {
        return None;
    }
    let high = (bits >> 48) as u32;
    Some((high >> 8 & 0x80) | (high & 0x7f))
}

fn sf(x: bool) -> u32 {
    u32::from(x) << 31
}

fn bitfield(base: u32, x: bool, immr: u32, imms: u32, n: u32, d: u32) -> u32 {
    base | sf(x) | u32::from(x) << 22 | immr << 16 | imms << 10 | n << 5 | d
}

const UBFM: u32 = 0x5300_0000;
const SBFM: u32 = 0x1300_0000;
const BFM: u32 = 0x3300_0000;

fn shift_kind(name: &str) -> Result<u32, Unknown> {
    ["lsl", "lsr", "asr", "ror"]
        .iter()
        .position(|s| *s == name)
        .map(|at| at as u32)
        .ok_or(Unknown)
}

fn add_sub(sub: bool, flags: bool, operands: &[Operand]) -> Encoded {
    let [Gpr { n: d, x, sp: d_sp }, Gpr { n, sp: n_sp, .. }, rest @ ..] = operands else {
        return Err(Unknown);
    };
    if flags && *d_sp {
        return Err(Unknown);
    }
    let base = sf(*x) | u32::from(flags) << 29 | n << 5 | d;
    let op = |sub: bool| u32::from(sub) << 30;
    match rest {
        [Imm(value), rest @ ..] => {
            // Register 31 is the stack pointer here.
            if (*n == 31 && !n_sp) || (*d == 31 && !d_sp && !flags) {
                return Err(Unknown);
            }
            let (sub, value) = if *value < 0 {
                (!sub, value.checked_neg().ok_or(Unknown)?)
            } else {
                (sub, *value)
            };
            let (high, value) = match rest {
                [] if value > 0xfff && value & 0xfff == 0 => (1, value >> 12),
                [] | [Modifier("lsl", Some(0))] => (0, value),
                [Modifier("lsl", Some(12))] => (1, value),
                _ => return Err(Unknown),
            };
            if value > 0xfff {
                return Err(Unknown);
            }
            Ok(0x1100_0000 | base | op(sub) | high << 22 | (value as u32) << 10)
        }
        [Gpr {
            n: m,
            x: m_x,
            sp: false,
        }, rest @ ..] => {
            let extended = |option: u32, amount: u32| {
                if amount > 4 {
                    return Err(Unknown);
                }
                Ok(0x0b20_0000 | base | op(sub) | m << 16 | option << 13 | amount << 10)
            };
            match rest {
                [Modifier(name, amount)] if extension(name).is_ok() && *name != "lsl" => {
                    extended(extension(name)?, amount.unwrap_or(0))
                }
                _ if m_x != x => Err(Unknown),
                _ => {
                    let (kind, amount) = match rest {
                        [] => (0, 0),
                        [Modifier(name, Some(amount))] => (shift_kind(name)?, *amount),
                        _ => return Err(Unknown),
                    };
                    if *d_sp || *n_sp {
                        if kind != 0 {
                            return Err(Unknown);
                        }
                        return extended(if *x { 3 } else { 2 }, amount);
                    }
                    if kind == 3 || amount >= if *x { 64 } else { 32 } {
                        return Err(Unknown);
                    }
                    Ok(0x0b00_0000 | base | op(sub) | kind << 22 | m << 16 | amount << 10)
                }
            }
        }
        _ => Err(Unknown),
    }
}

/// `opc` is 0 for `and`, 1 for `orr`, 2 for `eor` and 3 for `ands`.
fn logical(opc: u32, invert: bool, operands: &[Operand]) -> Encoded {
    let [Gpr { n: d, x, sp }, Gpr { n, sp: false, .. }, rest @ ..] = operands else {
        return Err(Unknown);
    };
    let base = sf(*x) | opc << 29 | n << 5 | d;
    match rest {
        [Imm(value)] => {
            let value = if invert { !*value } else { *value };
            if !*x && i64::from(value as u32) != value && i64::from(value as i32) != value {
                return Err(Unknown);
            }
            if *d == 31 && !*sp && opc != 3 {
                return Err(Unknown);
            }
            Ok(0x1200_0000 | base | bitmask(value as u64, *x).ok_or(Unknown)? << 10)
        }
        [Gpr {
            n: m,
            x: m_x,
            sp: false,
        }, rest @ ..]
            if m_x == x && !*sp =>
        {
            let (kind, amount) = match rest {
                [] => (0, 0),
                [Modifier(name, Some(amount))] => (shift_kind(name)?, *amount),
                _ => return Err(Unknown),
            };
            if amount >= if *x { 64 } else { 32 } {
                return Err(Unknown);
            }
            Ok(0x0a00_0000 | base | kind << 22 | u32::from(invert) << 21 | m << 16 | amount << 10)
        }
        _ => Err(Unknown),
    }
}

fn move_wide(opc: u32, operands: &[Operand]) -> Encoded {
    let [Gpr { n, x, sp: false }, Imm(value), rest @ ..] = operands else {
        return Err(Unknown);
    };
    let shift = match rest {
        [] => 0,
        [Modifier("lsl", Some(shift))] if shift % 16 == 0 => shift / 16,
        _ => return Err(Unknown),
    };
    if !(0..=0xffff).contains(value) || shift >= if *x { 4 } else { 2 } {
        return Err(Unknown);
    }
    Ok(0x1280_0000 | sf(*x) | opc << 29 | shift << 21 | (*value as u32) << 5 | n)
}

fn move_immediate(d: u32, x: bool, value: i64) -> Encoded {
    let width = if x { 64 } else { 32 };
    let mask = if x { u64::MAX } else { 0xffff_ffff };
    if !x && i64::from(value as u32) != value && i64::from(value as i32) != value {
        return Err(Unknown);
    }
    let value = value as u64 & mask;
    for (opc, value) in [(2, value), (0, !value & mask)] {
        for shift in (0..width).step_by(16) {
            if value & !(0xffff << shift) == 0 {
                return Ok(0x1280_0000
                    | sf(x)
                    | opc << 29
                    | (shift as u32 / 16) << 21
                    | ((value >> shift) as u32) << 5
                    | d);
            }
        }
    }
    let field = bitmask(value, x).ok_or(Unknown)?;
    Ok(0x3200_0000 | sf(x) | field << 10 | 31 << 5 | d)
}

fn lane_field(size: u32, index: u32) -> u32 {
    (index * 2 + 1) << size
}

fn mov(operands: &[Operand]) -> Encoded {
    match operands {
        [Gpr { n: d, x, sp }, Gpr {
            n,
            x: n_x,
            sp: n_sp,
        }] if x == n_x => {
            if *sp || *n_sp {
                if (*d == 31 && !*sp) || (*n == 31 && !*n_sp) {
                    return Err(Unknown);
                }
                return Ok(0x1100_0000 | sf(*x) | n << 5 | d);
            }
            Ok(0x2a00_03e0 | sf(*x) | n << 16 | d)
        }
        [Gpr { n, x, sp: false }, Imm(value)] => move_immediate(*n, *x, *value),
        [Gpr { .. }, Lane { size, .. }] if *size >= 2 => umov(operands),
        [Lane { .. }, Gpr { .. } | Lane { .. }] => ins(operands),
        [Vector(d, a), Vector(n, b)] if a == b => {
            Ok(0x0ea0_1c00 | a.q() << 30 | n << 16 | n << 5 | d)
        }
        [Fp { .. }, Lane { .. }] => dup(operands),
        _ => Err(Unknown),
    }
}

fn ins(operands: &[Operand]) -> Encoded {
    match operands {
        [Lane { n: d, size, index }, Gpr { n, x, sp: false }] if *x == (*size == 3) => {
            Ok(0x4e00_1c00 | lane_field(*size, *index) << 16 | n << 5 | d)
        }
        [Lane { n: d, size, index }, Lane {
            n,
            size: from_size,
            index: from,
        }] if size == from_size => {
            Ok(0x6e00_0400 | lane_field(*size, *index) << 16 | from << (size + 11) | n << 5 | d)
        }
        _ => Err(Unknown),
    }
}

fn umov(operands: &[Operand]) -> Encoded {
    match operands {
        [Gpr { n: d, x, sp: false }, Lane { n, size, index }] if *x == (*size == 3) => {
            Ok(0x0e00_3c00 | u32::from(*x) << 30 | lane_field(*size, *index) << 16 | n << 5 | d)
        }
        _ => Err(Unknown),
    }
}

fn dup(operands: &[Operand]) -> Encoded {
    match operands {
        [Vector(d, a), Gpr { n, x, sp: false }]
            if *x == (a.size() == 3) && *a != Arrangement::D1 =>
        {
            Ok(0x0e00_0c00 | a.q() << 30 | lane_field(a.size(), 0) << 16 | n << 5 | d)
        }
        [Vector(d, a), Lane { n, size, index }] if a.size() == *size => {
            Ok(0x0e00_0400 | a.q() << 30 | lane_field(*size, *index) << 16 | n << 5 | d)
        }
        [Fp { n: d, size: d_size }, Lane { n, size, index }] if d_size == size => {
            Ok(0x5e00_0400 | lane_field(*size, *index) << 16 | n << 5 | d)
        }
        _ => Err(Unknown),
    }
}

/// Size, vector and operation fields of a load or store.
fn access(mnemonic: &str, register: &Operand) -> Result<(u32, u32, u32, u32), Unknown> {
    let load = mnemonic.starts_with("ld");
    let (n, x) = match register {
        Fp { n, size } => {
            let plain = matches!(mnemonic, "ldr" | "str" | "ldur" | "stur");
            return if !plain {
                Err(Unknown)
            } else if *size == 4 {
                Ok((0, 1, if load { 3 } else { 2 }, *n))
            } else {
                Ok((*size, 1, u32::from(load), *n))
            };
        }
        Gpr { n, x, sp: false } => (*n, *x),
        _ => return Err(Unknown),
    };
    let signed = if x { 2 } else { 3 };
    let (size, opc, only_w) = match &mnemonic[if mnemonic.contains("ur") { 4 } else { 3 }..] {
        "" => (if x { 3 } else { 2 }, u32::from(load), false),
        "b" => (0, u32::from(load), true),
        "h" => (1, u32::from(load), true),
        "sb" if load => (0, signed, false),
        "sh" if load => (1, signed, false),
        "sw" if load && x => (2, 2, false),
        _ => return Err(Unknown),
    };
    if only_w && x {
        return Err(Unknown);
    }
    Ok((size, 0, opc, n))
}

fn load_store(mnemonic: &str, operands: &[Operand], fixups: &mut Vec<Fixup>) -> Encoded {
    let [register, Memory { base, offset, pre }, rest @ ..] = operands else {
        return Err(Unknown);
    };
    let (size, v, opc, t) = access(mnemonic, register)?;
    let scale = if v == 1 && opc >= 2 { 4 } else { size };
    let fields = size << 30 | v << 26 | opc << 22 | base << 5 | t;
    let unscaled = |value: i64, mode: u32| {
        if !(-256..256).contains(&value) {
            return Err(Unknown);
        }
        Ok(0x3800_0000 | fields | (value as u32 & 0x1ff) << 12 | mode << 10)
    };
    match (offset, rest) {
        (Offset::None, [Imm(value)]) if !pre => return unscaled(*value, 1),
        (_, []) => {}
        _ => return Err(Unknown),
    }
    let value = match offset {
        Offset::None => 0,
        Offset::Imm(value) => *value,
        Offset::Symbol(kind, name, addend) => {
            if *pre {
                return Err(Unknown);
            }
            fixups.push(Fixup::new(*kind, name, *addend));
            return Ok(0x3900_0000 | fields);
        }
        Offset::Reg(m, option, amount) => {
            if *pre || (amount.is_some_and(|amount| amount != 0 && amount != scale)) {
                return Err(Unknown);
            }
            let scaled = amount.is_some_and(|amount| amount == scale);
            return Ok(0x3820_0800 | fields | m << 16 | option << 13 | u32::from(scaled) << 12);
        }
    };
    if *pre {
        return unscaled(value, 3);
    }
    if mnemonic.contains("ur") {
        return unscaled(value, 0);
    }
    if value >= 0 && value & ((1 << scale) - 1) == 0 && value >> scale < 4096 {
        return Ok(0x3900_0000 | fields | ((value >> scale) as u32) << 10);
    }
    unscaled(value, 0)
}

fn load_store_pair(mnemonic: &str, operands: &[Operand]) -> Encoded {
    let [first, second, Memory { base, offset, pre }, rest @ ..] = operands else {
        return Err(Unknown);
    };
    let (opc, v, scale, t, t2) = match (first, second) {
        (
            Gpr { n, x, sp: false },
            Gpr {
                n: n2,
                x: x2,
                sp: false,
            },
        ) if x == x2 => {
            if mnemonic == "ldpsw" {
                if !x {
                    return Err(Unknown);
                }
                (1, 0, 2, n, n2)
            } else if *x {
                (2, 0, 3, n, n2)
            } else {
                (0, 0, 2, n, n2)
            }
        }
        (Fp { n, size }, Fp { n: n2, size: size2 })
            if size == size2 && *size >= 2 && mnemonic != "ldpsw" =>
        {
            (size - 2, 1, *size, n, n2)
        }
        _ => return Err(Unknown),
    };
    let (mode, value) = match (offset, pre, rest) {
        (Offset::None, false, [Imm(value)]) => (1, *value),
        (Offset::None, false, []) => (2, 0),
        (Offset::Imm(value), false, []) => (2, *value),
        (Offset::Imm(value), true, []) => (3, *value),
        _ => return Err(Unknown),
    };
    let mode = if matches!(mnemonic, "ldnp" | "stnp") {
        if mode != 2 {
            return Err(Unknown);
        }
        0
    } else {
        mode
    };
    let scaled = value >> scale;
    if scaled << scale != value || !(-64..64).contains(&scaled) {
        return Err(Unknown);
    }
    let load = u32::from(mnemonic.starts_with("ld"));
    Ok(0x2800_0000
        | opc << 30
        | v << 26
        | mode << 23
        | load << 22
        | (scaled as u32 & 0x7f) << 15
        | t2 << 10
        | base << 5
        | t)
}

/// Loads and stores with acquire, release or exclusive semantics, and atomic
/// memory operations.
fn atomic(mnemonic: &str, operands: &[Operand]) -> Option<Encoded> {
    let base_register = match operands.last()? {
        Memory {
            base,
            offset: Offset::None | Offset::Imm(0),
            pre: false,
        } => *base,
        _ => return None,
    };
    let registers: Vec<(u32, bool)> = operands[..operands.len() - 1]
        .iter()
        .map(|operand| match operand {
            Gpr { n, x, sp: false } => Some((*n, *x)),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let base = base_register << 5;
    let pair = |code: u32, status: Option<u32>, t: (u32, bool), t2: (u32, bool)| {
        (t.1 == t2.1).then(|| {
            Ok(code | u32::from(t.1) << 30 | status.unwrap_or(31) << 16 | t2.0 << 10 | base | t.0)
        })
    };
    match (mnemonic, registers.as_slice()) {
        ("ldxp", [t, t2]) => return pair(0x8860_0000, None, *t, *t2),
        ("ldaxp", [t, t2]) => return pair(0x8860_8000, None, *t, *t2),
        ("stxp", [s, t, t2]) => return pair(0x8820_0000, Some(s.0), *t, *t2),
        ("stlxp", [s, t, t2]) => return pair(0x8820_8000, Some(s.0), *t, *t2),
        _ => {}
    }
    let (stem, narrow) = match mnemonic.strip_suffix('b') {
        Some(stem) => (stem, Some(0)),
        None => match mnemonic.strip_suffix('h') {
            Some(stem) => (stem, Some(1)),
            None => (mnemonic, None),
        },
    };
    let size = |x: bool| match narrow {
        Some(_) if x => None,
        Some(size) => Some(size << 30),
        None => Some(if x { 3 << 30 } else { 2 << 30 }),
    };
    let simple = match stem {
        "ldxr" => 0x085f_7c00,
        "ldaxr" => 0x085f_fc00,
        "ldar" => 0x08df_fc00,
        "ldapr" => 0x38bf_c000,
        "stlr" => 0x089f_fc00,
        _ => 0,
    };
    if simple != 0 {
        let [t] = registers.as_slice() else {
            return None;
        };
        return Some(Ok(simple | size(t.1)? | base | t.0));
    }
    let exclusive = match stem {
        "stxr" => 0x0800_7c00,
        "stlxr" => 0x0800_fc00,
        _ => 0,
    };
    if exclusive != 0 {
        let [(s, false), t] = registers.as_slice() else {
            return None;
        };
        return Some(Ok(exclusive | size(t.1)? | s << 16 | base | t.0));
    }
    let (operation, order) = ["al", "a", "l", ""].iter().find_map(|order| {
        let operation = stem.strip_suffix(order)?;
        let known = matches!(
            operation,
            "cas" | "swp" | "ldadd" | "ldclr" | "ldeor" | "ldset"
        ) || matches!(operation, "ldsmax" | "ldsmin" | "ldumax" | "ldumin");
        known.then_some((operation, *order))
    })?;
    let acquire = u32::from(order.contains('a'));
    let release = u32::from(order.contains('l'));
    let [s, t] = registers.as_slice() else {
        return None;
    };
    if s.1 != t.1 {
        return None;
    }
    let fields = size(t.1)? | s.0 << 16 | base | t.0;
    if operation == "cas" {
        return Some(Ok(0x08a0_7c00 | acquire << 22 | release << 15 | fields));
    }
    let operation = match operation {
        "ldadd" => 0,
        "ldclr" => 1,
        "ldeor" => 2,
        "ldset" => 3,
        "ldsmax" => 4,
        "ldsmin" => 5,
        "ldumax" => 6,
        "ldumin" => 7,
        _ => 8,
    };
    Some(Ok(0x3820_0000
        | acquire << 23
        | release << 22
        | operation << 12
        | fields))
}

fn scalar_type(size: u32) -> Result<u32, Unknown> {
    Ok(match size {
        1 => 3,
        2 => 0,
        3 => 1,
        _ => return Err(Unknown),
    } << 22)
}

fn floating(mnemonic: &str, operands: &[Operand]) -> Option<Encoded> {
    Some(match operands {
        [Fp { n: d, size: a }, Fp { n, size: b }, Fp { n: m, size: c }] if a == b && b == c => {
            let code = match mnemonic {
                "fmul" => 0x1e20_0800,
                "fdiv" => 0x1e20_1800,
                "fadd" => 0x1e20_2800,
                "fsub" => 0x1e20_3800,
                "fmax" => 0x1e20_4800,
                "fmin" => 0x1e20_5800,
                "fmaxnm" => 0x1e20_6800,
                "fminnm" => 0x1e20_7800,
                "fnmul" => 0x1e20_8800,
                _ => return None,
            };
            scalar_type(*a).map(|ty| code | ty | m << 16 | n << 5 | d)
        }
        [Fp { n: d, size: a }, Fp { n, size: b }] => {
            let code = match mnemonic {
                "fcvt" => {
                    if a == b || !(1..=3).contains(a) {
                        return None;
                    }
                    let to = [3, 0, 1][*a as usize - 1];
                    return Some(
                        scalar_type(*b).map(|ty| 0x1e22_4000 | ty | to << 15 | n << 5 | d),
                    );
                }
                "fcmp" | "fcmpe" if a == b => {
                    let e = u32::from(mnemonic == "fcmpe") << 4;
                    return Some(scalar_type(*a).map(|ty| 0x1e20_2000 | ty | e | n << 16 | d << 5));
                }
                _ if a != b => return None,
                "fmov" => 0x1e20_4000,
                "fabs" => 0x1e20_c000,
                "fneg" => 0x1e21_4000,
                "fsqrt" => 0x1e21_c000,
                "frintn" => 0x1e24_4000,
                "frintp" => 0x1e24_c000,
                "frintm" => 0x1e25_4000,
                "frintz" => 0x1e25_c000,
                "frinta" => 0x1e26_4000,
                "frintx" => 0x1e27_4000,
                "frinti" => 0x1e27_c000,
                _ => return None,
            };
            scalar_type(*a).map(|ty| code | ty | n << 5 | d)
        }
        [Fp { n, size }, Float(value)] => match mnemonic {
            "fcmp" | "fcmpe" if *value == 0.0 => {
                let e = u32::from(mnemonic == "fcmpe") << 4;
                scalar_type(*size).map(|ty| 0x1e20_2008 | ty | e | n << 5)
            }
            "fmov" => {
                let immediate = float_immediate(*value)?;
                scalar_type(*size).map(|ty| 0x1e20_1000 | ty | immediate << 13 | n)
            }
            _ => return None,
        },
        [Fp { n: d, size: a }, Fp { n, .. }, Fp { n: m, .. }, last] => {
            let code = match (mnemonic, last) {
                ("fcsel", Name(name)) => match condition(name) {
                    Ok(condition) => 0x1e20_0c00 | condition << 12,
                    Err(_) => return None,
                },
                ("fmadd", Fp { n, .. }) => 0x1f00_0000 | n << 10,
                ("fmsub", Fp { n, .. }) => 0x1f00_8000 | n << 10,
                ("fnmadd", Fp { n, .. }) => 0x1f20_0000 | n << 10,
                ("fnmsub", Fp { n, .. }) => 0x1f20_8000 | n << 10,
                _ => return None,
            };
            scalar_type(*a).map(|ty| code | ty | m << 16 | n << 5 | d)
        }
        [Gpr { n: d, x, sp: false }, Fp { n, size }] => {
            let code = match mnemonic {
                "fmov" if *x == (*size == 3) => 0x1e26_0000,
                "fcvtns" => 0x1e20_0000,
                "fcvtnu" => 0x1e21_0000,
                "fcvtas" => 0x1e24_0000,
                "fcvtau" => 0x1e25_0000,
                "fcvtps" => 0x1e28_0000,
                "fcvtpu" => 0x1e29_0000,
                "fcvtms" => 0x1e30_0000,
                "fcvtmu" => 0x1e31_0000,
                "fcvtzs" => 0x1e38_0000,
                "fcvtzu" => 0x1e39_0000,
                _ => return None,
            };
            scalar_type(*size).map(|ty| code | sf(*x) | ty | n << 5 | d)
        }
        [Fp { n: d, size }, Gpr { n, x, sp: false }] => {
            let code = match mnemonic {
                "fmov" if *x == (*size == 3) => 0x1e27_0000,
                "scvtf" => 0x1e22_0000,
                "ucvtf" => 0x1e23_0000,
                _ => return None,
            };
            scalar_type(*size).map(|ty| code | sf(*x) | ty | n << 5 | d)
        }
        [Gpr {
            n: d,
            x: true,
            sp: false,
        }, Lane {
            n,
            size: 3,
            index: 1,
        }] if mnemonic == "fmov" => Ok(0x9eae_0000 | n << 5 | d),
        [Lane {
            n: d,
            size: 3,
            index: 1,
        }, Gpr {
            n,
            x: true,
            sp: false,
        }] if mnemonic == "fmov" => Ok(0x9eaf_0000 | n << 5 | d),
        _ => return None,
    })
}

const U: u32 = 1 << 29;
/// Set in the size field of some floating-point operations.
const HIGH: u32 = 1 << 23;

fn three_same(mnemonic: &str) -> Option<u32> {
    let integer = [
        ("shadd", 0),
        ("sqadd", 1),
        ("srhadd", 2),
        ("shsub", 4),
        ("sqsub", 5),
        ("cmgt", 6),
        ("cmge", 7),
        ("sshl", 8),
        ("sqshl", 9),
        ("srshl", 10),
        ("sqrshl", 11),
        ("smax", 12),
        ("smin", 13),
        ("sabd", 14),
        ("saba", 15),
        ("add", 16),
        ("cmtst", 17),
        ("mla", 18),
        ("mul", 19),
        ("smaxp", 20),
        ("sminp", 21),
        ("sqdmulh", 22),
        ("addp", 23),
        ("uhadd", U),
        ("uqadd", U | 1),
        ("urhadd", U | 2),
        ("uhsub", U | 4),
        ("uqsub", U | 5),
        ("cmhi", U | 6),
        ("cmhs", U | 7),
        ("ushl", U | 8),
        ("uqshl", U | 9),
        ("urshl", U | 10),
        ("uqrshl", U | 11),
        ("umax", U | 12),
        ("umin", U | 13),
        ("uabd", U | 14),
        ("uaba", U | 15),
        ("sub", U | 16),
        ("cmeq", U | 17),
        ("mls", U | 18),
        ("pmul", U | 19),
        ("umaxp", U | 20),
        ("uminp", U | 21),
        ("sqrdmulh", U | 22),
    ];
    let code = integer.iter().find(|(name, _)| *name == mnemonic)?.1;
    Some(0x0e20_0400 | (code & U) | (code & 31) << 11)
}

fn three_same_float(mnemonic: &str) -> Option<u32> {
    let operations = [
        ("fmaxnm", 0x18),
        ("fmla", 0x19),
        ("fadd", 0x1a),
        ("fmulx", 0x1b),
        ("fcmeq", 0x1c),
        ("fmax", 0x1e),
        ("frecps", 0x1f),
        ("fminnm", HIGH | 0x18),
        ("fmls", HIGH | 0x19),
        ("fsub", HIGH | 0x1a),
        ("fmin", HIGH | 0x1e),
        ("frsqrts", HIGH | 0x1f),
        ("fmaxnmp", U | 0x18),
        ("faddp", U | 0x1a),
        ("fmul", U | 0x1b),
        ("fcmge", U | 0x1c),
        ("facge", U | 0x1d),
        ("fmaxp", U | 0x1e),
        ("fdiv", U | 0x1f),
        ("fminnmp", U | HIGH | 0x18),
        ("fabd", U | HIGH | 0x1a),
        ("fcmgt", U | HIGH | 0x1c),
        ("facgt", U | HIGH | 0x1d),
        ("fminp", U | HIGH | 0x1e),
    ];
    let code = operations.iter().find(|(name, _)| *name == mnemonic)?.1;
    Some(0x0e20_0400 | (code & (U | HIGH)) | (code & 31) << 11)
}

fn three_different(stem: &str) -> Option<(u32, bool, bool)> {
    // Whether the first source is wide, and whether the result is narrow.
    let operations = [
        ("saddl", 0),
        ("saddw", 1),
        ("ssubl", 2),
        ("ssubw", 3),
        ("addhn", 4),
        ("sabal", 5),
        ("subhn", 6),
        ("sabdl", 7),
        ("smlal", 8),
        ("sqdmlal", 9),
        ("smlsl", 10),
        ("sqdmlsl", 11),
        ("smull", 12),
        ("sqdmull", 13),
        ("pmull", 14),
        ("uaddl", U),
        ("uaddw", U | 1),
        ("usubl", U | 2),
        ("usubw", U | 3),
        ("raddhn", U | 4),
        ("uabal", U | 5),
        ("rsubhn", U | 6),
        ("uabdl", U | 7),
        ("umlal", U | 8),
        ("umlsl", U | 10),
        ("umull", U | 12),
    ];
    let code = operations.iter().find(|(name, _)| *name == stem)?.1;
    let operation = code & 31;
    Some((
        0x0e20_0000 | (code & U) | operation << 12,
        operation == 1 || operation == 3,
        operation == 4 || operation == 6,
    ))
}

fn two_register(mnemonic: &str) -> Option<u32> {
    let operations = [
        ("rev64", 0),
        ("rev16", 1),
        ("saddlp", 2),
        ("suqadd", 3),
        ("cls", 4),
        ("cnt", 5),
        ("sadalp", 6),
        ("sqabs", 7),
        ("abs", 11),
        ("rev32", U),
        ("uaddlp", U | 2),
        ("usqadd", U | 3),
        ("clz", U | 4),
        ("uadalp", U | 6),
        ("sqneg", U | 7),
        ("neg", U | 11),
    ];
    let code = operations.iter().find(|(name, _)| *name == mnemonic)?.1;
    Some(0x0e20_0800 | (code & U) | (code & 31) << 12)
}

fn two_register_float(mnemonic: &str) -> Option<u32> {
    let operations = [
        ("frintn", 24),
        ("frintm", 25),
        ("fcvtns", 26),
        ("fcvtms", 27),
        ("fcvtas", 28),
        ("scvtf", 29),
        ("fabs", HIGH | 15),
        ("frintp", HIGH | 24),
        ("frintz", HIGH | 25),
        ("fcvtps", HIGH | 26),
        ("fcvtzs", HIGH | 27),
        ("frecpe", HIGH | 29),
        ("frinta", U | 24),
        ("frintx", U | 25),
        ("fcvtnu", U | 26),
        ("fcvtmu", U | 27),
        ("fcvtau", U | 28),
        ("ucvtf", U | 29),
        ("fneg", U | HIGH | 15),
        ("frinti", U | HIGH | 25),
        ("fcvtpu", U | HIGH | 26),
        ("fcvtzu", U | HIGH | 27),
        ("frsqrte", U | HIGH | 29),
        ("fsqrt", U | HIGH | 31),
    ];
    let code = operations.iter().find(|(name, _)| *name == mnemonic)?.1;
    Some(0x0e20_0800 | (code & (U | HIGH)) | (code & 31) << 12)
}

/// Base code, whether the shift is to the left, and whether the result is
/// narrower or wider than the source.
fn shift_immediate(stem: &str) -> Option<(u32, bool, i32)> {
    let operations = [
        ("sshr", 0, false, 0),
        ("ssra", 2, false, 0),
        ("srshr", 4, false, 0),
        ("srsra", 6, false, 0),
        ("shl", 10, true, 0),
        ("sqshl", 14, true, 0),
        ("shrn", 16, false, -1),
        ("rshrn", 17, false, -1),
        ("sqshrn", 18, false, -1),
        ("sqrshrn", 19, false, -1),
        ("sshll", 20, true, 1),
        ("ushr", U, false, 0),
        ("usra", U | 2, false, 0),
        ("urshr", U | 4, false, 0),
        ("ursra", U | 6, false, 0),
        ("sri", U | 8, false, 0),
        ("sli", U | 10, true, 0),
        ("sqshlu", U | 12, true, 0),
        ("uqshl", U | 14, true, 0),
        ("sqshrun", U | 16, false, -1),
        ("sqrshrun", U | 17, false, -1),
        ("uqshrn", U | 18, false, -1),
        ("uqrshrn", U | 19, false, -1),
        ("ushll", U | 20, true, 1),
    ];
    let (_, code, left, change) = *operations.iter().find(|(name, ..)| *name == stem)?;
    Some((0x0f00_0400 | (code & U) | (code & 31) << 11, left, change))
}

fn shift_field(size: u32, left: bool, amount: i64) -> Option<u32> {
    let bits = 8i64 << size;
    let field = if left {
        (0..bits).contains(&amount).then_some(bits + amount)?
    } else {
        (1..=bits).contains(&amount).then_some(2 * bits - amount)?
    };
    Some((field as u32) << 16)
}

fn move_vector_immediate(d: u32, a: Arrangement, invert: bool, rest: &[Operand]) -> Option<u32> {
    let [Imm(value), rest @ ..] = rest else {
        return None;
    };
    let field = |value: u32| (value & 0xe0) << 11 | (value & 0x1f) << 5;
    let q = a.q() << 30;
    if a.size() == 3 {
        if invert || !rest.is_empty() || a.q() == 0 {
            return None;
        }
        let bytes = value.to_le_bytes();
        let mut bits = 0;
        for (at, byte) in bytes.iter().enumerate() {
            match byte {
                0 => {}
                0xff => bits |= 1 << at,
                _ => return None,
            }
        }
        return Some(0x6f00_e400 | field(bits) | d);
    }
    let value = u32::try_from(*value).ok().filter(|v| *v < 256)?;
    let shift = match rest {
        [] => 0,
        [Modifier("lsl", Some(shift))] if shift % 8 == 0 => shift / 8,
        _ => return None,
    };
    let mode = match a.size() {
        0 if shift == 0 && !invert => 14,
        1 if shift < 2 => 8 | shift << 1,
        2 if shift < 4 => shift << 1,
        _ => return None,
    };
    Some(0x0f00_0400 | q | u32::from(invert) << 29 | mode << 12 | field(value) | d)
}

fn structure_access(mnemonic: &str, operands: &[Operand]) -> Option<u32> {
    let load = mnemonic.starts_with("ld");
    let width: u32 = mnemonic[2..].trim_end_matches('r').parse().ok()?;
    let replicate = mnemonic.ends_with('r');
    let [List {
        first,
        count,
        arrangement,
    }, Memory {
        base,
        offset: Offset::None,
        pre: false,
    }, rest @ ..] = operands
    else {
        return None;
    };
    let post = match rest {
        [] => 0,
        [Imm(bytes)] => {
            let expected = if replicate {
                i64::from(*count) << arrangement.size()
            } else {
                (i64::from(*count) * 8) << arrangement.q()
            };
            if *bytes != expected {
                return None;
            }
            1 << 23 | 31 << 16
        }
        [Gpr {
            n,
            x: true,
            sp: false,
        }] if *n != 31 => 1 << 23 | n << 16,
        _ => return None,
    };
    let fields = arrangement.q() << 30
        | u32::from(load) << 22
        | arrangement.size() << 10
        | post
        | base << 5
        | first;
    if replicate {
        return (load && width == 1 && *count == 1).then_some(0x0d00_c000 | fields);
    }
    let operation = match (width, count) {
        (1, 1) => 7,
        (1, 2) => 10,
        (1, 3) => 6,
        (1, 4) => 2,
        (2, 2) => 8,
        (3, 3) => 4,
        (4, 4) => 0,
        _ => return None,
    };
    if width > 1 && *arrangement == Arrangement::D1 {
        return None;
    }
    Some(0x0c00_0000 | operation << 12 | fields)
}

fn simd(mnemonic: &str, operands: &[Operand]) -> Option<u32> {
    use Arrangement::*;
    match (mnemonic, operands) {
        ("ld1" | "ld2" | "ld3" | "ld4" | "st1" | "st2" | "st3" | "st4" | "ld1r", _) => {
            return structure_access(mnemonic, operands);
        }
        ("movi" | "mvni", [Vector(d, a), rest @ ..]) => {
            return move_vector_immediate(*d, *a, mnemonic == "mvni", rest);
        }
        ("fmov", [Vector(d, a), Float(value)]) => {
            let value = float_immediate(*value)?;
            let code = match a {
                S2 | S4 => 0x0f00_f400 | a.q() << 30,
                D2 => 0x6f00_f400,
                _ => return None,
            };
            return Some(code | (value & 0xe0) << 11 | (value & 0x1f) << 5 | d);
        }
        (
            "tbl" | "tbx",
            [Vector(d, a), List {
                first,
                count,
                arrangement: B16,
            }, Vector(m, b)],
        ) if a == b && a.size() == 0 => {
            let extend = u32::from(mnemonic == "tbx") << 12;
            return Some(
                0x0e00_0000 | a.q() << 30 | m << 16 | (count - 1) << 13 | extend | first << 5 | d,
            );
        }
        ("ext", [Vector(d, a), Vector(n, b), Vector(m, c), Imm(at)])
            if a == b && b == c && a.size() == 0 && (0..8i64 << a.q()).contains(at) =>
        {
            return Some(0x2e00_0000 | a.q() << 30 | m << 16 | (*at as u32) << 11 | n << 5 | d);
        }
        ("eor3" | "bcax", [Vector(d, B16), Vector(n, B16), Vector(m, B16), Vector(a, B16)]) => {
            let code = if mnemonic == "eor3" {
                0xce00_0000
            } else {
                0xce20_0000
            };
            return Some(code | m << 16 | a << 10 | n << 5 | d);
        }
        ("udot" | "sdot", [Vector(d, a), Vector(n, b), Vector(m, c)])
            if b == c && matches!((a, b), (S2, B8) | (S4, B16)) =>
        {
            let code = if mnemonic == "udot" {
                0x2e80_9400
            } else {
                0x0e80_9400
            };
            return Some(code | a.q() << 30 | m << 16 | n << 5 | d);
        }
        ("aese" | "aesd" | "aesmc" | "aesimc", [Vector(d, B16), Vector(n, B16)]) => {
            let code = match mnemonic {
                "aese" => 0x4e28_4800,
                "aesd" => 0x4e28_5800,
                "aesmc" => 0x4e28_6800,
                _ => 0x4e28_7800,
            };
            return Some(code | n << 5 | d);
        }
        ("sha256h" | "sha256h2", [Fp { n: d, size: 4 }, Fp { n, size: 4 }, Vector(m, S4)]) => {
            let code = if mnemonic == "sha256h" {
                0x5e00_4000
            } else {
                0x5e00_5000
            };
            return Some(code | m << 16 | n << 5 | d);
        }
        ("sha256su1", [Vector(d, S4), Vector(n, S4), Vector(m, S4)]) => {
            return Some(0x5e00_6000 | m << 16 | n << 5 | d);
        }
        ("sha256su0", [Vector(d, S4), Vector(n, S4)]) => return Some(0x5e28_2800 | n << 5 | d),
        ("mvn" | "not", [Vector(d, a), Vector(n, b)]) if a == b && a.size() == 0 => {
            return Some(0x2e20_5800 | a.q() << 30 | n << 5 | d);
        }
        ("rbit", [Vector(d, a), Vector(n, b)]) if a == b && a.size() == 0 => {
            return Some(0x2e60_5800 | a.q() << 30 | n << 5 | d);
        }
        ("smov", [Gpr { n: d, x, sp: false }, Lane { n, size, index }])
            if *size < 2 || (*x && *size == 2) =>
        {
            return Some(
                0x0e00_2c00 | u32::from(*x) << 30 | lane_field(*size, *index) << 16 | n << 5 | d,
            );
        }
        ("addp", [Fp { n: d, size: 3 }, Vector(n, D2)]) => {
            return Some(0x5ef1_b800 | n << 5 | d);
        }
        ("faddp", [Fp { n: d, size: 2 }, Vector(n, S2)]) => return Some(0x7e30_d800 | n << 5 | d),
        ("faddp", [Fp { n: d, size: 3 }, Vector(n, D2)]) => return Some(0x7e70_d800 | n << 5 | d),
        _ => {}
    }
    match operands {
        [Vector(d, a), Vector(n, b), Vector(m, c)] => {
            let registers = m << 16 | n << 5 | d;
            if a == b && b == c {
                let q = a.q() << 30;
                if let Some(code) = match mnemonic {
                    "and" => Some(0x0e20_1c00),
                    "bic" => Some(0x0e60_1c00),
                    "orr" => Some(0x0ea0_1c00),
                    "orn" => Some(0x0ee0_1c00),
                    "eor" => Some(0x2e20_1c00),
                    "bsl" => Some(0x2e60_1c00),
                    "bit" => Some(0x2ea0_1c00),
                    "bif" => Some(0x2ee0_1c00),
                    _ => None,
                } {
                    return (a.size() == 0).then_some(code | q | registers);
                }
                if *a == D1 {
                    return None;
                }
                let permute = match mnemonic {
                    "uzp1" => 1,
                    "trn1" => 2,
                    "zip1" => 3,
                    "uzp2" => 5,
                    "trn2" => 6,
                    "zip2" => 7,
                    _ => 0,
                };
                if permute != 0 {
                    return Some(0x0e00_0800 | q | a.size() << 22 | permute << 12 | registers);
                }
                if let Some(code) = three_same(mnemonic) {
                    let operation = code >> 11 & 31;
                    let no_doubles = matches!(operation, 0 | 2 | 4 | 12..=15 | 18..=22);
                    if no_doubles && a.size() == 3 {
                        return None;
                    }
                    return Some(code | q | a.size() << 22 | registers);
                }
                if let Some(code) = three_same_float(mnemonic) {
                    return (a.size() >= 2).then_some(code | q | (a.size() - 2) << 22 | registers);
                }
                return None;
            }
            let (stem, upper) = match mnemonic.strip_suffix('2') {
                Some(stem) => (stem, 1),
                None => (mnemonic, 0),
            };
            let (code, wide_first, narrow) = three_different(stem)?;
            let (wide, small) = if narrow { (*c, *a) } else { (*a, *c) };
            let first = if wide_first || narrow { wide } else { small };
            let polynomial = stem == "pmull";
            let sizes = match (wide, small.size()) {
                (H8, 0) | (S4, 1) | (D2, 2) => !polynomial || small.size() == 0,
                (Q1, 3) => polynomial,
                _ => false,
            };
            (sizes && *b == first && small.q() == upper)
                .then_some(code | upper << 30 | small.size() << 22 | registers)
        }
        [Vector(d, a), Vector(n, b), Imm(amount)] => {
            let registers = n << 5 | d;
            if *amount == 0 && a == b && *a != D1 {
                let compare = match mnemonic {
                    "cmgt" => Some(8),
                    "cmeq" => Some(9),
                    "cmlt" => Some(10),
                    "cmge" => Some(U | 8),
                    "cmle" => Some(U | 9),
                    _ => None,
                };
                if let Some(code) = compare {
                    return Some(
                        0x0e20_0800
                            | (code & U)
                            | (code & 31) << 12
                            | a.q() << 30
                            | a.size() << 22
                            | registers,
                    );
                }
            }
            let (stem, upper) = match mnemonic.strip_suffix('2') {
                Some(stem) => (stem, 1),
                None => (mnemonic, 0),
            };
            let (code, left, change) = shift_immediate(stem)?;
            let small = match change {
                0 if upper == 0 && a == b && *a != D1 => *a,
                1 if a.size() == b.size() + 1 && a.q() == 1 && b.q() == upper => *b,
                -1 if a.size() + 1 == b.size() && b.q() == 1 && a.q() == upper => *a,
                _ => return None,
            };
            Some(code | small.q() << 30 | shift_field(small.size(), left, *amount)? | registers)
        }
        [Vector(d, a), Vector(n, b)] => {
            let registers = n << 5 | d;
            let (stem, upper) = match mnemonic.strip_suffix('2') {
                Some(stem) => (stem, 1),
                None => (mnemonic, 0),
            };
            let narrowing = match stem {
                "xtn" => 0x0e21_2800,
                "sqxtn" => 0x0e21_4800,
                "sqxtun" => 0x2e21_2800,
                "uqxtn" => 0x2e21_4800,
                _ => 0,
            };
            if narrowing != 0 {
                return (a.size() + 1 == b.size() && b.q() == 1 && a.q() == upper)
                    .then_some(narrowing | upper << 30 | a.size() << 22 | registers);
            }
            if matches!(stem, "sxtl" | "uxtl") {
                let stem = if stem == "sxtl" { "sshll" } else { "ushll" };
                let full = if upper == 1 {
                    format!("{stem}2")
                } else {
                    stem.to_string()
                };
                return simd(&full, &[operands[0].clone(), operands[1].clone(), Imm(0)]);
            }
            match (stem, a, b) {
                ("fcvtl", D2, S2 | S4) if b.q() == upper => {
                    return Some(0x0e61_7800 | upper << 30 | registers);
                }
                ("fcvtn", S2 | S4, D2) if a.q() == upper => {
                    return Some(0x0e61_6800 | upper << 30 | registers);
                }
                _ => {}
            }
            if matches!(mnemonic, "uaddlp" | "saddlp" | "uadalp" | "sadalp") {
                return (a.size() == b.size() + 1 && a.q() == b.q() && b.size() < 3)
                    .then_some(two_register(mnemonic)? | b.q() << 30 | b.size() << 22 | registers);
            }
            if a != b || *a == D1 {
                return None;
            }
            if let Some(code) = two_register(mnemonic) {
                let largest = match mnemonic {
                    "rev16" | "cnt" => 0,
                    "rev32" => 1,
                    "rev64" | "cls" | "clz" => 2,
                    _ => 3,
                };
                return (a.size() <= largest)
                    .then_some(code | a.q() << 30 | a.size() << 22 | registers);
            }
            let code = two_register_float(mnemonic)?;
            (a.size() >= 2).then_some(code | a.q() << 30 | (a.size() - 2) << 22 | registers)
        }
        [Fp { n: d, size }, Vector(n, a)] => {
            let (code, longer) = match mnemonic {
                "addv" => (0x0e31_b800, 0),
                "smaxv" => (0x0e30_a800, 0),
                "sminv" => (0x0e31_a800, 0),
                "umaxv" => (0x2e30_a800, 0),
                "uminv" => (0x2e31_a800, 0),
                "saddlv" => (0x0e30_3800, 1),
                "uaddlv" => (0x2e30_3800, 1),
                _ => return None,
            };
            (*size == a.size() + longer && !matches!(a, S2 | D1 | D2 | Q1))
                .then_some(code | a.q() << 30 | a.size() << 22 | n << 5 | d)
        }
        [Fp { n: d, size: 3 }, Fp { n, size: 3 }, Fp { n: m, size: 3 }] => {
            let code = three_same(mnemonic)?;
            let operation = code >> 11 & 31;
            matches!(operation, 1 | 5..=11 | 16 | 17)
                .then_some(code | 0x50c0_0000 | m << 16 | n << 5 | d)
        }
        [Fp { n: d, size: 3 }, Fp { n, size: 3 }, Imm(amount)] => {
            let (code, left, change) = shift_immediate(mnemonic)?;
            (change == 0)
                .then_some(code | 0x5000_0000 | shift_field(3, left, *amount)? | n << 5 | d)
        }
        _ => None,
    }
}

fn system_register(name: &str) -> Option<u32> {
    Some(match name {
        "nzcv" => 0xd53b_4200,
        "fpcr" => 0xd53b_4400,
        "fpsr" => 0xd53b_4420,
        "tpidr_el0" => 0xd53b_d040,
        "tpidrro_el0" => 0xd53b_d060,
        "cntfrq_el0" => 0xd53b_e000,
        "cntpct_el0" => 0xd53b_e020,
        "cntvct_el0" => 0xd53b_e040,
        "ctr_el0" => 0xd53b_0020,
        _ => return None,
    })
}

fn barrier(name: &str) -> Option<u32> {
    Some(match name {
        "sy" => 15,
        "st" => 14,
        "ld" => 13,
        "ish" => 11,
        "ishst" => 10,
        "ishld" => 9,
        "nsh" => 7,
        "nshst" => 6,
        "nshld" => 5,
        "osh" => 3,
        "oshst" => 2,
        "oshld" => 1,
        _ => return None,
    })
}

fn branch(code: u32, kind: FixupKind, target: &Operand, fixups: &mut Vec<Fixup>) -> Encoded {
    match target {
        Symbol(FixupKind::Plain, name, addend) => fixups.push(Fixup::new(kind, name, *addend)),
        Name(name) => fixups.push(Fixup::new(kind, name, 0)),
        _ => return Err(Unknown),
    }
    Ok(code)
}

/// Encodes an instruction and adds the fixups that it needs.
pub(super) fn encode(line: &Line<'_>, fixups: &mut Vec<Fixup>) -> Encoded {
    let mnemonic = line.mnemonic;
    let operands: Vec<Operand> = super::split_operands(line.operands)
        .into_iter()
        .map(|text| operand(text).ok_or(Unknown))
        .collect::<Result<_, _>>()?;
    let operands = operands.as_slice();
    if operands
        .iter()
        .any(|operand| matches!(operand, Vector(..) | Lane { .. } | List { .. }))
    {
        let general = match mnemonic {
            "mov" => mov(operands),
            "ins" => ins(operands),
            "umov" => umov(operands),
            "dup" => dup(operands),
            "fmov" => floating(mnemonic, operands).unwrap_or(Err(Unknown)),
            _ => Err(Unknown),
        };
        return general.or_else(|_| simd(mnemonic, operands).ok_or(Unknown));
    }
    if mnemonic.starts_with(['l', 's', 'c']) {
        if let Some(code) = atomic(mnemonic, operands) {
            return code;
        }
    }
    let zero = |x: bool| Gpr {
        n: 31,
        x,
        sp: false,
    };
    if let Some(name) = mnemonic.strip_prefix("b.") {
        let [target] = operands else {
            return Err(Unknown);
        };
        return branch(
            0x5400_0000 | condition(name)?,
            FixupKind::Branch19,
            target,
            fixups,
        );
    }
    match (mnemonic, operands) {
        ("add", [Gpr { .. }, Gpr { n, sp, .. }, Symbol(kind, name, addend)]) => {
            use FixupKind::*;
            let [Gpr { n: d, x: true, .. }, ..] = operands else {
                return Err(Unknown);
            };
            if !matches!(kind, PageOffset | TlsHigh | TlsLow) || (*n == 31 && !sp) {
                return Err(Unknown);
            }
            fixups.push(Fixup::new(*kind, name, *addend));
            let high = u32::from(*kind == TlsHigh) << 22;
            Ok(0x9100_0000 | high | n << 5 | d)
        }
        ("add" | "sub" | "adds" | "subs", [Gpr { .. }, ..]) => {
            add_sub(mnemonic.starts_with('s'), mnemonic.ends_with('s'), operands)
        }
        ("cmp" | "cmn", [Gpr { x, .. }, ..]) => {
            let mut full = vec![zero(*x)];
            full.extend_from_slice(operands);
            add_sub(mnemonic == "cmp", true, &full)
        }
        ("neg" | "negs", [d @ Gpr { x, .. }, rest @ ..]) => {
            let mut full = vec![d.clone(), zero(*x)];
            full.extend_from_slice(rest);
            add_sub(true, mnemonic == "negs", &full)
        }
        (
            "adc" | "adcs" | "sbc" | "sbcs",
            [Gpr { n: d, x, sp: false }, Gpr { n, sp: false, .. }, Gpr {
                n: m, sp: false, ..
            }],
        ) => {
            let code = match mnemonic {
                "adc" => 0x1a00_0000,
                "adcs" => 0x3a00_0000,
                "sbc" => 0x5a00_0000,
                _ => 0x7a00_0000,
            };
            Ok(code | sf(*x) | m << 16 | n << 5 | d)
        }
        ("and" | "bic", _) => logical(0, mnemonic == "bic", operands),
        ("orr" | "orn", _) => logical(1, mnemonic == "orn", operands),
        ("eor" | "eon", _) => logical(2, mnemonic == "eon", operands),
        ("ands" | "bics", _) => logical(3, mnemonic == "bics", operands),
        ("tst", [Gpr { x, .. }, ..]) => {
            let mut full = vec![zero(*x)];
            full.extend_from_slice(operands);
            logical(3, false, &full)
        }
        ("mvn", [d @ Gpr { x, .. }, rest @ ..]) => {
            let mut full = vec![d.clone(), zero(*x)];
            full.extend_from_slice(rest);
            logical(1, true, &full)
        }
        ("mov", _) => mov(operands),
        ("movz", _) => move_wide(2, operands),
        ("movn", _) => move_wide(0, operands),
        ("movk", _) => move_wide(3, operands),
        (
            "lsl" | "lsr" | "asr" | "ror",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Imm(amount)],
        ) if x == n_x => {
            let width = if *x { 64 } else { 32 };
            let amount = u32::try_from(*amount).map_err(|_| Unknown)?;
            if amount >= width {
                return Err(Unknown);
            }
            Ok(match mnemonic {
                "lsl" => bitfield(
                    UBFM,
                    *x,
                    (width - amount) % width,
                    width - 1 - amount,
                    *n,
                    *d,
                ),
                "lsr" => bitfield(UBFM, *x, amount, width - 1, *n, *d),
                "asr" => bitfield(SBFM, *x, amount, width - 1, *n, *d),
                _ => bitfield(0x1380_0000, *x, *n, amount, *n, *d),
            })
        }
        (
            "extr",
            [Gpr { n: d, x, sp: false }, Gpr { n, sp: false, .. }, Gpr {
                n: m, sp: false, ..
            }, Imm(amount)],
        ) if (0..if *x { 64 } else { 32 }).contains(amount) => {
            Ok(bitfield(0x1380_0000, *x, *m, *amount as u32, *n, *d))
        }
        (
            "ubfx" | "sbfx" | "ubfiz" | "sbfiz" | "bfi" | "bfxil",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Imm(at), Imm(bits)],
        ) if x == n_x => {
            let width = if *x { 64 } else { 32 };
            if *at < 0 || *bits < 1 || at + bits > width {
                return Err(Unknown);
            }
            let (at, bits, width) = (*at as u32, *bits as u32, width as u32);
            let code = match mnemonic {
                "ubfx" | "ubfiz" => UBFM,
                "sbfx" | "sbfiz" => SBFM,
                _ => BFM,
            };
            let (immr, imms) = if matches!(mnemonic, "ubfx" | "sbfx" | "bfxil") {
                (at, at + bits - 1)
            } else {
                ((width - at) % width, bits - 1)
            };
            Ok(bitfield(code, *x, immr, imms, *n, *d))
        }
        (
            "sxtb" | "sxth" | "sxtw" | "uxtb" | "uxth" | "uxtw",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: false,
                sp: false,
            }],
        ) => {
            let bits = match &mnemonic[3..] {
                "b" => 7,
                "h" => 15,
                _ if *x => 31,
                _ => return Err(Unknown),
            };
            Ok(match (mnemonic.starts_with('s'), bits) {
                (true, _) => bitfield(SBFM, *x, 0, bits, *n, *d),
                (false, _) => bitfield(UBFM, *x, 0, bits, *n, *d),
            })
        }
        (
            _,
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Gpr {
                n: m,
                x: m_x,
                sp: false,
            }],
        ) => {
            let registers = m << 16 | n << 5 | d;
            let same = match mnemonic {
                "udiv" => 0x1ac0_0800,
                "sdiv" => 0x1ac0_0c00,
                "lsl" | "lslv" => 0x1ac0_2000,
                "lsr" | "lsrv" => 0x1ac0_2400,
                "asr" | "asrv" => 0x1ac0_2800,
                "ror" | "rorv" => 0x1ac0_2c00,
                "mul" => 0x1b00_7c00,
                "mneg" => 0x1b00_fc00,
                _ => 0,
            };
            if same != 0 {
                return (x == n_x && n_x == m_x)
                    .then_some(same | sf(*x) | registers)
                    .ok_or(Unknown);
            }
            let code = match (mnemonic, *x, *n_x, *m_x) {
                ("smulh", true, true, true) => 0x9b40_7c00,
                ("umulh", true, true, true) => 0x9bc0_7c00,
                ("smull", true, false, false) => 0x9b20_7c00,
                ("umull", true, false, false) => 0x9ba0_7c00,
                ("crc32b", false, false, false) => 0x1ac0_4000,
                ("crc32h", false, false, false) => 0x1ac0_4400,
                ("crc32w", false, false, false) => 0x1ac0_4800,
                ("crc32x", false, false, true) => 0x9ac0_4c00,
                ("crc32cb", false, false, false) => 0x1ac0_5000,
                ("crc32ch", false, false, false) => 0x1ac0_5400,
                ("crc32cw", false, false, false) => 0x1ac0_5800,
                ("crc32cx", false, false, true) => 0x9ac0_5c00,
                _ => return Err(Unknown),
            };
            Ok(code | registers)
        }
        (
            _,
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Gpr {
                n: m,
                x: m_x,
                sp: false,
            }, Gpr {
                n: a,
                x: a_x,
                sp: false,
            }],
        ) => {
            let registers = m << 16 | a << 10 | n << 5 | d;
            let same = x == n_x && n_x == m_x && m_x == a_x;
            let long = *x && !*n_x && !*m_x && *a_x;
            let code = match mnemonic {
                "madd" if same => 0x1b00_0000 | sf(*x),
                "msub" if same => 0x1b00_8000 | sf(*x),
                "smaddl" if long => 0x9b20_0000,
                "smsubl" if long => 0x9b20_8000,
                "umaddl" if long => 0x9ba0_0000,
                "umsubl" if long => 0x9ba0_8000,
                _ => return Err(Unknown),
            };
            Ok(code | registers)
        }
        (
            "csel" | "csinc" | "csinv" | "csneg",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Gpr {
                n: m,
                x: m_x,
                sp: false,
            }, Name(name)],
        ) if x == n_x && n_x == m_x => {
            let code = match mnemonic {
                "csel" => 0x1a80_0000,
                "csinc" => 0x1a80_0400,
                "csinv" => 0x5a80_0000,
                _ => 0x5a80_0400,
            };
            Ok(code | sf(*x) | m << 16 | condition(name)? << 12 | n << 5 | d)
        }
        ("cset" | "csetm", [Gpr { n: d, x, sp: false }, Name(name)]) => {
            let code = if mnemonic == "cset" {
                0x1a9f_07e0
            } else {
                0x5a9f_03e0
            };
            Ok(code | sf(*x) | (condition(name)? ^ 1) << 12 | d)
        }
        (
            "cinc" | "cinv" | "cneg",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }, Name(name)],
        ) if x == n_x => {
            let code = match mnemonic {
                "cinc" => 0x1a80_0400,
                "cinv" => 0x5a80_0000,
                _ => 0x5a80_0400,
            };
            Ok(code | sf(*x) | n << 16 | (condition(name)? ^ 1) << 12 | n << 5 | d)
        }
        ("ccmp" | "ccmn", [Gpr { n, x, sp: false }, second, Imm(flags), Name(name)])
            if (0..16).contains(flags) =>
        {
            let code = if mnemonic == "ccmp" {
                0x7a40_0000
            } else {
                0x3a40_0000
            };
            let second = match second {
                Gpr {
                    n: m,
                    x: m_x,
                    sp: false,
                } if m_x == x => m << 16,
                Imm(value) if (0..32).contains(value) => 0x800 | (*value as u32) << 16,
                _ => return Err(Unknown),
            };
            Ok(code | sf(*x) | second | condition(name)? << 12 | n << 5 | *flags as u32)
        }
        (
            "fccmp" | "fccmpe",
            [Fp { n, size }, Fp { n: m, size: m_size }, Imm(flags), Name(name)],
        ) if size == m_size && (0..16).contains(flags) => {
            let e = u32::from(mnemonic == "fccmpe") << 4;
            Ok(0x1e20_0400
                | scalar_type(*size)?
                | m << 16
                | condition(name)? << 12
                | n << 5
                | e
                | *flags as u32)
        }
        (
            "rbit" | "rev16" | "rev" | "rev32" | "clz" | "cls",
            [Gpr { n: d, x, sp: false }, Gpr {
                n,
                x: n_x,
                sp: false,
            }],
        ) if x == n_x => {
            let code = match mnemonic {
                "rbit" => 0,
                "rev16" => 1,
                "rev" if *x => 3,
                "rev" => 2,
                "rev32" if *x => 2,
                "clz" => 4,
                "cls" => 5,
                _ => return Err(Unknown),
            };
            Ok(0x5ac0_0000 | sf(*x) | code << 10 | n << 5 | d)
        }
        ("b", [target]) => branch(0x1400_0000, FixupKind::Branch26, target, fixups),
        ("bl", [target]) => branch(0x9400_0000, FixupKind::Branch26, target, fixups),
        ("cbz" | "cbnz", [Gpr { n, x, sp: false }, target]) => {
            let code = if mnemonic == "cbz" {
                0x3400_0000
            } else {
                0x3500_0000
            };
            branch(code | sf(*x) | n, FixupKind::Branch19, target, fixups)
        }
        ("tbz" | "tbnz", [Gpr { n, x, sp: false }, Imm(bit), target])
            if (0..if *x { 64 } else { 32 }).contains(bit) =>
        {
            let code = if mnemonic == "tbz" {
                0x3600_0000
            } else {
                0x3700_0000
            };
            let bit = *bit as u32;
            branch(
                code | (bit >> 5) << 31 | (bit & 31) << 19 | n,
                FixupKind::Branch14,
                target,
                fixups,
            )
        }
        (
            "br",
            [Gpr {
                n,
                x: true,
                sp: false,
            }],
        ) => Ok(0xd61f_0000 | n << 5),
        (
            "blr",
            [Gpr {
                n,
                x: true,
                sp: false,
            }],
        ) => Ok(0xd63f_0000 | n << 5),
        ("ret", []) => Ok(0xd65f_03c0),
        (
            "ret",
            [Gpr {
                n,
                x: true,
                sp: false,
            }],
        ) => Ok(0xd65f_0000 | n << 5),
        (
            "adrp",
            [Gpr {
                n,
                x: true,
                sp: false,
            }, Symbol(kind, name, addend)],
        ) => {
            let kind = match kind {
                FixupKind::Plain => FixupKind::Page,
                FixupKind::Page | FixupKind::GotPage | FixupKind::TlvPage => *kind,
                _ => return Err(Unknown),
            };
            fixups.push(Fixup::new(kind, name, *addend));
            Ok(0x9000_0000 | n)
        }
        (
            "adr",
            [Gpr {
                n,
                x: true,
                sp: false,
            }, Symbol(FixupKind::Plain, name, addend)],
        ) => {
            fixups.push(Fixup::new(FixupKind::Address21, name, *addend));
            Ok(0x1000_0000 | n)
        }
        ("nop", []) => Ok(0xd503_201f),
        ("yield", []) => Ok(0xd503_203f),
        ("wfe", []) => Ok(0xd503_205f),
        ("wfi", []) => Ok(0xd503_207f),
        ("sev", []) => Ok(0xd503_209f),
        ("clrex", []) => Ok(0xd503_3f5f),
        ("isb", []) => Ok(0xd503_3fdf),
        ("dmb", [Name(name)]) => Ok(0xd503_30bf | barrier(name).ok_or(Unknown)? << 8),
        ("dsb", [Name(name)]) => Ok(0xd503_309f | barrier(name).ok_or(Unknown)? << 8),
        ("brk", [Imm(value)]) if (0..0x10000).contains(value) => {
            Ok(0xd420_0000 | (*value as u32) << 5)
        }
        ("svc", [Imm(value)]) if (0..0x10000).contains(value) => {
            Ok(0xd400_0001 | (*value as u32) << 5)
        }
        (
            "mrs",
            [Gpr {
                n,
                x: true,
                sp: false,
            }, Name(name)],
        ) => Ok(system_register(&name.to_ascii_lowercase()).ok_or(Unknown)? | n),
        (
            "msr",
            [Name(name), Gpr {
                n,
                x: true,
                sp: false,
            }],
        ) => {
            let read = system_register(&name.to_ascii_lowercase()).ok_or(Unknown)?;
            Ok((read & !(1 << 21)) | n)
        }
        ("ldp" | "stp" | "ldnp" | "stnp" | "ldpsw", _) => load_store_pair(mnemonic, operands),
        _ if mnemonic.starts_with("ldr")
            || mnemonic.starts_with("str")
            || mnemonic.starts_with("ldur")
            || mnemonic.starts_with("stur") =>
        {
            load_store(mnemonic, operands, fixups)
        }
        _ => floating(mnemonic, operands)
            .unwrap_or(Err(Unknown))
            .or_else(|_| simd(mnemonic, operands).ok_or(Unknown)),
    }
}
