//! x86-64 instruction encoding, for operands in AT&T order.

use super::expression::{parse, split_operands, Value};
use super::{Fixup, FixupKind, Line, Unknown};

/// The condition, target and offset of a jump whose size is not known yet.
type Jump = (Option<u8>, String, i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    None,
    Rip,
    Register(u8),
}

#[derive(Debug, Clone, PartialEq)]
struct Memory {
    segment: Option<u8>,
    base: Base,
    /// Register and logarithm of the scale.
    index: Option<(u8, u8)>,
    offset: i64,
    symbol: Option<(FixupKind, String)>,
}

#[derive(Debug, Clone, PartialEq)]
enum Operand {
    /// General register and its size in bytes.
    Register(u8, u8),
    /// `%ah`, `%ch`, `%dh` and `%bh`, as encoded.
    High(u8),
    Xmm(u8),
    Ymm(u8),
    Stack(u8),
    Immediate(i64),
    Memory(Memory),
    Indirect(Box<Operand>),
    Name(String, i64),
}

use Operand::{High, Immediate, Indirect, Name, Register, Stack, Xmm, Ymm};

fn register(name: &str) -> Option<Operand> {
    const NAMES: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    const LOW: [&str; 8] = ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    let index = |digits: &str| digits.parse::<u8>().ok().filter(|n| *n < 16);
    if let Some(digits) = name.strip_prefix("xmm") {
        return index(digits).map(Xmm);
    }
    if let Some(digits) = name.strip_prefix("ymm") {
        return index(digits).map(Ymm);
    }
    if name == "st" {
        return Some(Stack(0));
    }
    if let Some(at) = LOW.iter().position(|low| *low == name) {
        return Some(Register(at as u8, 1));
    }
    if let Some(at) = ["ah", "ch", "dh", "bh"]
        .iter()
        .position(|high| *high == name)
    {
        return Some(High(at as u8 + 4));
    }
    let (size, rest) = match name.as_bytes().first()? {
        b'r' => (8, &name[1..]),
        b'e' => (4, &name[1..]),
        _ => (2, name),
    };
    if let Some(at) = NAMES.iter().position(|name| *name == rest) {
        return Some(Register(at as u8, size));
    }
    if size != 8 {
        return None;
    }
    let (digits, size) = match rest.as_bytes().last()? {
        b'd' => (&rest[..rest.len() - 1], 4),
        b'w' => (&rest[..rest.len() - 1], 2),
        b'b' => (&rest[..rest.len() - 1], 1),
        _ => (rest, 8),
    };
    index(digits).filter(|n| *n >= 8).map(|n| Register(n, size))
}

fn memory(text: &str) -> Option<Memory> {
    let (segment, text) = if let Some(rest) = text.strip_prefix("%fs:") {
        (Some(0x64), rest)
    } else if let Some(rest) = text.strip_prefix("%gs:") {
        (Some(0x65), rest)
    } else {
        (None, text)
    };
    let (offset, registers) = match text.strip_suffix(')') {
        Some(rest) => {
            let open = rest.rfind('(')?;
            (rest[..open].trim(), Some(&rest[open + 1..]))
        }
        None => (text, None),
    };
    let mut result = Memory {
        segment,
        base: Base::None,
        index: None,
        offset: 0,
        symbol: None,
    };
    if !offset.is_empty() {
        let (offset, kind) = match offset.split_once('@') {
            None => (offset.to_string(), FixupKind::Relative(0)),
            Some((name, after)) => {
                let end = after.find(['+', '-']).unwrap_or(after.len());
                let kind = match &after[..end] {
                    "GOTPCREL" => FixupKind::GotReference(0),
                    "TLVP" => FixupKind::Tlv(0),
                    _ => return None,
                };
                (format!("{name}{}", &after[end..]), kind)
            }
        };
        match parse(&offset)? {
            Value::Constant(value) => result.offset = value,
            Value::Symbol {
                name,
                minus: None,
                addend,
            } => {
                result.offset = addend;
                result.symbol = Some((kind, name));
            }
            Value::Symbol { .. } => return None,
        }
    }
    let Some(registers) = registers else {
        // An absolute address is only of use with a segment.
        return (segment.is_some() && result.symbol.is_none()).then_some(result);
    };
    let parts = split_operands(registers);
    let general = |name: &str| match register(name.strip_prefix('%')?)? {
        Register(n, 8) => Some(n),
        _ => None,
    };
    match parts.as_slice() {
        ["%rip"] => {
            result.base = Base::Rip;
            return result.symbol.is_some().then_some(result);
        }
        [base] => result.base = Base::Register(general(base)?),
        [base, index, scale @ ..] => {
            if !base.is_empty() {
                result.base = Base::Register(general(base)?);
            }
            let scale = match scale {
                [] | ["1" | ""] => 0,
                ["2"] => 1,
                ["4"] => 2,
                ["8"] => 3,
                _ => return None,
            };
            let index = general(index)?;
            if index == 4 {
                return None;
            }
            result.index = Some((index, scale));
        }
        [] => return None,
    }
    result.symbol.is_none().then_some(result)
}

fn operand(text: &str) -> Option<Operand> {
    if let Some(value) = text.strip_prefix('$') {
        return match parse(value)? {
            Value::Constant(value) => Some(Immediate(value)),
            Value::Symbol { .. } => None,
        };
    }
    if let Some(target) = text.strip_prefix('*') {
        return Some(Indirect(Box::new(operand(target.trim())?)));
    }
    if text.starts_with('%') && !text.contains(':') {
        if let Some(index) = text
            .strip_prefix("%st(")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return index.parse().ok().filter(|n| *n < 8).map(Stack);
        }
        return register(&text[1..]);
    }
    if text.contains('(') || text.contains(':') {
        return memory(text).map(Operand::Memory);
    }
    match parse(text)? {
        Value::Symbol {
            name,
            minus: None,
            addend,
        } => Some(Name(name, addend)),
        _ => None,
    }
}

/// An opcode with its mandatory prefix: 0 for none, or 0x66, 0xf3 or 0xf2.
#[derive(Clone, Copy)]
struct Opcode {
    prefix: u8,
    /// 0 for the one-byte map, then `0f`, `0f 38` and `0f 3a`.
    map: u8,
    byte: u8,
}

const fn op(prefix: u8, map: u8, byte: u8) -> Opcode {
    Opcode { prefix, map, byte }
}

struct Encoder<'a> {
    code: &'a mut Vec<u8>,
    fixups: &'a mut Vec<Fixup>,
}

impl Encoder<'_> {
    /// Writes the operand fields. `after` is how many bytes of immediate
    /// operands follow.
    fn fields(&mut self, field: u8, operand: &Operand, after: u8) -> Result<(), Unknown> {
        let field = (field & 7) << 3;
        let memory = match operand {
            Register(n, _) | High(n) | Xmm(n) | Ymm(n) => {
                self.code.push(0xc0 | field | (n & 7));
                return Ok(());
            }
            Operand::Memory(memory) => memory,
            _ => return Err(Unknown),
        };
        let offset = i32::try_from(memory.offset).map_err(|_| Unknown)?;
        if memory.base == Base::Rip {
            let (kind, name) = memory.symbol.as_ref().ok_or(Unknown)?;
            self.code.push(field | 5);
            let kind = match kind {
                FixupKind::Relative(_) => FixupKind::Relative(after),
                FixupKind::GotLoad(_) => FixupKind::GotLoad(after),
                FixupKind::GotReference(_) => FixupKind::GotReference(after),
                FixupKind::Tlv(_) => FixupKind::Tlv(after),
                _ => return Err(Unknown),
            };
            let mut fixup = Fixup::new(kind, name, memory.offset);
            fixup.at = self.code.len();
            self.fixups.push(fixup);
            self.code.extend([0; 4]);
            return Ok(());
        }
        let Base::Register(base) = memory.base else {
            let (index, scale) = memory.index.unwrap_or((4, 0));
            self.code
                .extend([field | 4, scale << 6 | (index & 7) << 3 | 5]);
            self.code.extend(offset.to_le_bytes());
            return Ok(());
        };
        let mode = if offset == 0 && base & 7 != 5 {
            0
        } else if i8::try_from(offset).is_ok() {
            0x40
        } else {
            0x80
        };
        match memory.index {
            Some((index, scale)) => self
                .code
                .extend([mode | field | 4, scale << 6 | (index & 7) << 3 | (base & 7)]),
            None if base & 7 == 4 => self.code.extend([mode | field | 4, 0x24]),
            None => self.code.push(mode | field | (base & 7)),
        }
        match mode {
            0x40 => self.code.push(offset as u8),
            0x80 => self.code.extend(offset.to_le_bytes()),
            _ => {}
        }
        Ok(())
    }

    fn extension_bits(operand: &Operand) -> (u8, u8) {
        match operand {
            Register(n, _) | Xmm(n) | Ymm(n) => (0, n >> 3),
            Operand::Memory(memory) => (
                memory.index.map_or(0, |(index, _)| index >> 3),
                match memory.base {
                    Base::Register(n) => n >> 3,
                    _ => 0,
                },
            ),
            _ => (0, 0),
        }
    }

    /// Writes an instruction with a register field and a register or memory
    /// operand. `low` says that a byte register needs a prefix to be named.
    fn general(
        &mut self,
        opcode: Opcode,
        wide: bool,
        low: bool,
        field: u8,
        operand: &Operand,
        after: u8,
    ) -> Result<(), Unknown> {
        if let Operand::Memory(Memory {
            segment: Some(segment),
            ..
        }) = operand
        {
            self.code.push(*segment);
        }
        if opcode.prefix != 0 {
            self.code.push(opcode.prefix);
        }
        let (x, b) = Self::extension_bits(operand);
        let rex = u8::from(wide) << 3 | (field >> 3) << 2 | x << 1 | b;
        let high = matches!(operand, High(_));
        if rex != 0 || low {
            if high {
                return Err(Unknown);
            }
            self.code.push(0x40 | rex);
        }
        match opcode.map {
            0 => {}
            1 => self.code.push(0x0f),
            2 => self.code.extend([0x0f, 0x38]),
            _ => self.code.extend([0x0f, 0x3a]),
        }
        self.code.push(opcode.byte);
        self.fields(field, operand, after)
    }

    /// Writes a VEX-encoded instruction.
    #[allow(clippy::too_many_arguments)]
    fn vex(
        &mut self,
        opcode: Opcode,
        wide: bool,
        long: bool,
        field: u8,
        second: u8,
        operand: &Operand,
        after: u8,
    ) -> Result<(), Unknown> {
        let prefix = match opcode.prefix {
            0 => 0,
            0x66 => 1,
            0xf3 => 2,
            _ => 3,
        };
        if let Operand::Memory(Memory {
            segment: Some(_), ..
        }) = operand
        {
            return Err(Unknown);
        }
        let (x, b) = Self::extension_bits(operand);
        let r = (field >> 3) ^ 1;
        let last = (!second & 15) << 3 | u8::from(long) << 2 | prefix;
        if x == 0 && b == 0 && !wide && opcode.map == 1 {
            self.code.extend([0xc5, r << 7 | last]);
        } else {
            self.code.extend([
                0xc4,
                r << 7 | (x ^ 1) << 6 | (b ^ 1) << 5 | opcode.map,
                u8::from(wide) << 7 | last,
            ]);
        }
        self.code.push(opcode.byte);
        self.fields(field, operand, after)
    }

    fn immediate(&mut self, value: i64, size: u8) {
        self.code
            .extend_from_slice(&value.to_le_bytes()[..usize::from(size)]);
    }
}

/// Splits an operand-size suffix from an instruction name.
fn suffix(name: &str) -> Option<(&str, u8)> {
    let size = match name.as_bytes().last()? {
        b'b' => 1,
        b'w' => 2,
        b'l' => 4,
        b'q' => 8,
        _ => return None,
    };
    Some((&name[..name.len() - 1], size))
}

fn condition(name: &str) -> Option<u8> {
    Some(match name {
        "o" => 0,
        "no" => 1,
        "b" | "c" | "nae" => 2,
        "ae" | "nb" | "nc" => 3,
        "e" | "z" => 4,
        "ne" | "nz" => 5,
        "be" | "na" => 6,
        "a" | "nbe" => 7,
        "s" => 8,
        "ns" => 9,
        "p" | "pe" => 10,
        "np" | "po" => 11,
        "l" | "nge" => 12,
        "ge" | "nl" => 13,
        "le" | "ng" => 14,
        "g" | "nle" => 15,
        _ => return None,
    })
}

/// The value of an immediate for an operand of `size` bytes, sign-extended.
fn narrow(value: i64, size: u8) -> Result<i64, Unknown> {
    let bits = u32::from(size) * 8;
    if bits == 64 {
        return Ok(value);
    }
    // The backend may write a value whose upper bits do not matter.
    if !(-(1i64 << bits)..1i64 << bits).contains(&value) {
        return Err(Unknown);
    }
    Ok(value << (64 - bits) >> (64 - bits))
}

/// Whether a byte register has a prefix to tell it from `%ah` and the like.
fn is_low(operand: &Operand) -> bool {
    matches!(operand, Register(4..=7, 1))
}

/// How instructions with vector registers use their operands.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// `src, dst` in SSE, `src2, src1, dst` in AVX.
    Binary,
    /// `src, dst` in both.
    Unary,
    /// As above, with an immediate operand first.
    BinaryImmediate,
    UnaryImmediate,
}

fn vector_operation(name: &str) -> Option<(Opcode, Shape)> {
    use Shape::*;
    let packed = |byte| Some((op(0x66, 1, byte), Binary));
    let extended = |byte| Some((op(0x66, 2, byte), Binary));
    let widened = |byte| Some((op(0x66, 2, byte), Unary));
    let arithmetic = |name: &str| {
        let (stem, kind) = name.split_at_checked(name.len().checked_sub(2)?)?;
        let prefix = match kind {
            "ps" => 0,
            "pd" => 0x66,
            "ss" => 0xf3,
            "sd" => 0xf2,
            _ => return None,
        };
        let scalar = prefix >= 0xf2;
        let double = kind.ends_with('d');
        let (prefix, byte, shape) = match stem {
            "add" => (prefix, 0x58, Binary),
            "mul" => (prefix, 0x59, Binary),
            "sub" => (prefix, 0x5c, Binary),
            "min" => (prefix, 0x5d, Binary),
            "div" => (prefix, 0x5e, Binary),
            "max" => (prefix, 0x5f, Binary),
            "sqrt" => (prefix, 0x51, if scalar { Binary } else { Unary }),
            "rcp" if !double => (prefix, 0x53, if scalar { Binary } else { Unary }),
            "rsqrt" if !double => (prefix, 0x52, if scalar { Binary } else { Unary }),
            "cmp" => (prefix, 0xc2, BinaryImmediate),
            "ucomi" if scalar => (if double { 0x66 } else { 0 }, 0x2e, Unary),
            "comi" if scalar => (if double { 0x66 } else { 0 }, 0x2f, Unary),
            "and" if !scalar => (prefix, 0x54, Binary),
            "andn" if !scalar => (prefix, 0x55, Binary),
            "or" if !scalar => (prefix, 0x56, Binary),
            "xor" if !scalar => (prefix, 0x57, Binary),
            "unpckl" if !scalar => (prefix, 0x14, Binary),
            "unpckh" if !scalar => (prefix, 0x15, Binary),
            "shuf" if !scalar => (prefix, 0xc6, BinaryImmediate),
            "hadd" if !scalar => (if double { 0x66 } else { 0xf2 }, 0x7c, Binary),
            "hsub" if !scalar => (if double { 0x66 } else { 0xf2 }, 0x7d, Binary),
            "addsub" if !scalar => (if double { 0x66 } else { 0xf2 }, 0xd0, Binary),
            _ => return None,
        };
        Some((op(prefix, 1, byte), shape))
    };
    match name {
        "punpcklbw" => packed(0x60),
        "punpcklwd" => packed(0x61),
        "punpckldq" => packed(0x62),
        "packsswb" => packed(0x63),
        "pcmpgtb" => packed(0x64),
        "pcmpgtw" => packed(0x65),
        "pcmpgtd" => packed(0x66),
        "packuswb" => packed(0x67),
        "punpckhbw" => packed(0x68),
        "punpckhwd" => packed(0x69),
        "punpckhdq" => packed(0x6a),
        "packssdw" => packed(0x6b),
        "punpcklqdq" => packed(0x6c),
        "punpckhqdq" => packed(0x6d),
        "pcmpeqb" => packed(0x74),
        "pcmpeqw" => packed(0x75),
        "pcmpeqd" => packed(0x76),
        "paddq" => packed(0xd4),
        "pmullw" => packed(0xd5),
        "psubusb" => packed(0xd8),
        "psubusw" => packed(0xd9),
        "pminub" => packed(0xda),
        "pand" => packed(0xdb),
        "paddusb" => packed(0xdc),
        "paddusw" => packed(0xdd),
        "pmaxub" => packed(0xde),
        "pandn" => packed(0xdf),
        "pavgb" => packed(0xe0),
        "pavgw" => packed(0xe3),
        "pmulhuw" => packed(0xe4),
        "pmulhw" => packed(0xe5),
        "psubsb" => packed(0xe8),
        "psubsw" => packed(0xe9),
        "pminsw" => packed(0xea),
        "por" => packed(0xeb),
        "paddsb" => packed(0xec),
        "paddsw" => packed(0xed),
        "pmaxsw" => packed(0xee),
        "pxor" => packed(0xef),
        "pmuludq" => packed(0xf4),
        "pmaddwd" => packed(0xf5),
        "psadbw" => packed(0xf6),
        "psubb" => packed(0xf8),
        "psubw" => packed(0xf9),
        "psubd" => packed(0xfa),
        "psubq" => packed(0xfb),
        "paddb" => packed(0xfc),
        "paddw" => packed(0xfd),
        "paddd" => packed(0xfe),
        "pshufb" => extended(0x00),
        "phaddw" => extended(0x01),
        "phaddd" => extended(0x02),
        "phaddsw" => extended(0x03),
        "pmaddubsw" => extended(0x04),
        "phsubw" => extended(0x05),
        "phsubd" => extended(0x06),
        "phsubsw" => extended(0x07),
        "psignb" => extended(0x08),
        "psignw" => extended(0x09),
        "psignd" => extended(0x0a),
        "pmulhrsw" => extended(0x0b),
        "pmuldq" => extended(0x28),
        "pcmpeqq" => extended(0x29),
        "packusdw" => extended(0x2b),
        "pcmpgtq" => extended(0x37),
        "pminsb" => extended(0x38),
        "pminsd" => extended(0x39),
        "pminuw" => extended(0x3a),
        "pminud" => extended(0x3b),
        "pmaxsb" => extended(0x3c),
        "pmaxsd" => extended(0x3d),
        "pmaxuw" => extended(0x3e),
        "pmaxud" => extended(0x3f),
        "pmulld" => extended(0x40),
        "aesenc" => extended(0xdc),
        "aesenclast" => extended(0xdd),
        "aesdec" => extended(0xde),
        "aesdeclast" => extended(0xdf),
        "aesimc" => widened(0xdb),
        "ptest" => widened(0x17),
        "pabsb" => widened(0x1c),
        "pabsw" => widened(0x1d),
        "pabsd" => widened(0x1e),
        "pmovsxbw" => widened(0x20),
        "pmovsxbd" => widened(0x21),
        "pmovsxbq" => widened(0x22),
        "pmovsxwd" => widened(0x23),
        "pmovsxwq" => widened(0x24),
        "pmovsxdq" => widened(0x25),
        "pmovzxbw" => widened(0x30),
        "pmovzxbd" => widened(0x31),
        "pmovzxbq" => widened(0x32),
        "pmovzxwd" => widened(0x33),
        "pmovzxwq" => widened(0x34),
        "pmovzxdq" => widened(0x35),
        "phminposuw" => widened(0x41),
        "pshufd" => Some((op(0x66, 1, 0x70), UnaryImmediate)),
        "pshufhw" => Some((op(0xf3, 1, 0x70), UnaryImmediate)),
        "pshuflw" => Some((op(0xf2, 1, 0x70), UnaryImmediate)),
        "roundps" => Some((op(0x66, 3, 0x08), UnaryImmediate)),
        "roundpd" => Some((op(0x66, 3, 0x09), UnaryImmediate)),
        "roundss" => Some((op(0x66, 3, 0x0a), BinaryImmediate)),
        "roundsd" => Some((op(0x66, 3, 0x0b), BinaryImmediate)),
        "blendps" => Some((op(0x66, 3, 0x0c), BinaryImmediate)),
        "blendpd" => Some((op(0x66, 3, 0x0d), BinaryImmediate)),
        "pblendw" => Some((op(0x66, 3, 0x0e), BinaryImmediate)),
        "palignr" => Some((op(0x66, 3, 0x0f), BinaryImmediate)),
        "dpps" => Some((op(0x66, 3, 0x40), BinaryImmediate)),
        "dppd" => Some((op(0x66, 3, 0x41), BinaryImmediate)),
        "mpsadbw" => Some((op(0x66, 3, 0x42), BinaryImmediate)),
        "pclmulqdq" => Some((op(0x66, 3, 0x44), BinaryImmediate)),
        "insertps" => Some((op(0x66, 3, 0x21), BinaryImmediate)),
        "aeskeygenassist" => Some((op(0x66, 3, 0xdf), UnaryImmediate)),
        "pcmpestrm" => Some((op(0x66, 3, 0x60), UnaryImmediate)),
        "pcmpestri" => Some((op(0x66, 3, 0x61), UnaryImmediate)),
        "pcmpistrm" => Some((op(0x66, 3, 0x62), UnaryImmediate)),
        "pcmpistri" => Some((op(0x66, 3, 0x63), UnaryImmediate)),
        "cvtdq2ps" => Some((op(0, 1, 0x5b), Unary)),
        "cvtps2dq" => Some((op(0x66, 1, 0x5b), Unary)),
        "cvttps2dq" => Some((op(0xf3, 1, 0x5b), Unary)),
        "cvtdq2pd" => Some((op(0xf3, 1, 0xe6), Unary)),
        "cvtpd2dq" => Some((op(0xf2, 1, 0xe6), Unary)),
        "cvttpd2dq" => Some((op(0x66, 1, 0xe6), Unary)),
        "cvtps2pd" => Some((op(0, 1, 0x5a), Unary)),
        "cvtpd2ps" => Some((op(0x66, 1, 0x5a), Unary)),
        "cvtss2sd" => Some((op(0xf3, 1, 0x5a), Binary)),
        "cvtsd2ss" => Some((op(0xf2, 1, 0x5a), Binary)),
        "movddup" => Some((op(0xf2, 1, 0x12), Unary)),
        "movsldup" => Some((op(0xf3, 1, 0x12), Unary)),
        "movshdup" => Some((op(0xf3, 1, 0x16), Unary)),
        "movhlps" => Some((op(0, 1, 0x12), Binary)),
        "movlhps" => Some((op(0, 1, 0x16), Binary)),
        _ => arithmetic(name),
    }
}

/// Moves that load with one opcode and store with another.
fn vector_move(name: &str) -> Option<(Opcode, Opcode)> {
    let pair = |prefix, load, store| Some((op(prefix, 1, load), op(prefix, 1, store)));
    match name {
        "movups" => pair(0, 0x10, 0x11),
        "movupd" => pair(0x66, 0x10, 0x11),
        "movss" => pair(0xf3, 0x10, 0x11),
        "movsd" => pair(0xf2, 0x10, 0x11),
        "movaps" => pair(0, 0x28, 0x29),
        "movapd" => pair(0x66, 0x28, 0x29),
        "movdqa" => pair(0x66, 0x6f, 0x7f),
        "movdqu" => pair(0xf3, 0x6f, 0x7f),
        "movlps" => pair(0, 0x12, 0x13),
        "movlpd" => pair(0x66, 0x12, 0x13),
        "movhps" => pair(0, 0x16, 0x17),
        "movhpd" => pair(0x66, 0x16, 0x17),
        "lddqu" => pair(0xf2, 0xf0, 0),
        "movntdqa" => Some((op(0x66, 2, 0x2a), op(0x66, 1, 0))),
        "movntdq" => pair(0x66, 0, 0xe7),
        "movntps" => pair(0, 0, 0x2b),
        "movntpd" => pair(0x66, 0, 0x2b),
        _ => None,
    }
}

/// Opcode for a count in a register, and the opcode and field for one that is
/// an immediate.
fn vector_shift(name: &str) -> Option<(u8, u8, u8)> {
    Some(match name {
        "psrlw" => (0xd1, 0x71, 2),
        "psraw" => (0xe1, 0x71, 4),
        "psllw" => (0xf1, 0x71, 6),
        "psrld" => (0xd2, 0x72, 2),
        "psrad" => (0xe2, 0x72, 4),
        "pslld" => (0xf2, 0x72, 6),
        "psrlq" => (0xd3, 0x73, 2),
        "psrldq" => (0, 0x73, 3),
        "psllq" => (0xf3, 0x73, 6),
        "pslldq" => (0, 0x73, 7),
        _ => return None,
    })
}

/// Whether an integer or bitwise operation gives the same for both orders.
fn commutes(opcode: Opcode) -> bool {
    match (opcode.prefix, opcode.map) {
        (0 | 0x66, 1) if matches!(opcode.byte, 0x54 | 0x56 | 0x57) => true,
        (0x66, 1) => matches!(
            opcode.byte,
            0x74..=0x76
                | 0xd4
                | 0xd5
                | 0xda..=0xde
                | 0xe0
                | 0xe3..=0xe5
                | 0xea..=0xef
                | 0xf4..=0xf6
                | 0xfc..=0xfe
        ),
        _ => false,
    }
}

fn is_memory(operand: &Operand) -> bool {
    matches!(operand, Operand::Memory(_))
}

fn byte_immediate(value: i64) -> Result<u8, Unknown> {
    if (-128..256).contains(&value) {
        Ok(value as u8)
    } else {
        Err(Unknown)
    }
}

impl Encoder<'_> {
    fn sse(&mut self, name: &str, operands: &[Operand]) -> Result<(), Unknown> {
        if let Some((load, store)) = vector_move(name) {
            return match operands {
                [source, Xmm(d)]
                    if load.byte != 0 && (is_memory(source) || matches!(source, Xmm(_))) =>
                {
                    // These two only move to or from memory.
                    if matches!(source, Xmm(_)) && matches!(load.byte, 0x12 | 0x16 | 0xf0 | 0x2a) {
                        return Err(Unknown);
                    }
                    self.general(load, false, false, *d, source, 0)
                }
                [Xmm(s), target] if store.byte != 0 && is_memory(target) => {
                    self.general(store, false, false, *s, target, 0)
                }
                _ => Err(Unknown),
            };
        }
        if let Some((byte, immediate, field)) = vector_shift(name) {
            return match operands {
                [Immediate(count), target @ Xmm(_)] => {
                    self.general(op(0x66, 1, immediate), false, false, field, target, 1)?;
                    self.code.push(byte_immediate(*count)?);
                    Ok(())
                }
                [source, Xmm(d)]
                    if byte != 0 && (is_memory(source) || matches!(source, Xmm(_))) =>
                {
                    self.general(op(0x66, 1, byte), false, false, *d, source, 0)
                }
                _ => Err(Unknown),
            };
        }
        if let Some((opcode, shape)) = vector_operation(name) {
            let valid = |source: &Operand| is_memory(source) || matches!(source, Xmm(_));
            return match (shape, operands) {
                (Shape::Binary | Shape::Unary, [source, Xmm(d)]) if valid(source) => {
                    self.general(opcode, false, false, *d, source, 0)
                }
                (
                    Shape::BinaryImmediate | Shape::UnaryImmediate,
                    [Immediate(value), source, Xmm(d)],
                ) if valid(source) => {
                    self.general(opcode, false, false, *d, source, 1)?;
                    self.code.push(byte_immediate(*value)?);
                    Ok(())
                }
                _ => Err(Unknown),
            };
        }
        self.transfer(name, operands)
    }

    /// Moves between vector and general registers, and conversions.
    fn transfer(&mut self, name: &str, operands: &[Operand]) -> Result<(), Unknown> {
        let conversion = |stem: &str| {
            let rest = name.strip_prefix(stem)?;
            match rest {
                "" => Some(None),
                "l" => Some(Some(false)),
                "q" => Some(Some(true)),
                _ => None,
            }
        };
        for (stem, prefix) in [("cvtsi2sd", 0xf2), ("cvtsi2ss", 0xf3)] {
            let Some(wide) = conversion(stem) else {
                continue;
            };
            let [source, Xmm(d)] = operands else {
                return Err(Unknown);
            };
            let wide = match (source, wide) {
                (Register(_, 8), None | Some(true)) => true,
                (Register(_, 4), None | Some(false)) => false,
                (Operand::Memory(_), Some(wide)) => wide,
                _ => return Err(Unknown),
            };
            return self.general(op(prefix, 1, 0x2a), wide, false, *d, source, 0);
        }
        for (stem, prefix, byte) in [
            ("cvttsd2si", 0xf2, 0x2c),
            ("cvttss2si", 0xf3, 0x2c),
            ("cvtsd2si", 0xf2, 0x2d),
            ("cvtss2si", 0xf3, 0x2d),
        ] {
            let Some(wide) = conversion(stem) else {
                continue;
            };
            let [source, Register(d, size @ (4 | 8))] = operands else {
                return Err(Unknown);
            };
            if wide.is_some_and(|wide| wide != (*size == 8))
                || !(is_memory(source) || matches!(source, Xmm(_)))
            {
                return Err(Unknown);
            }
            return self.general(op(prefix, 1, byte), *size == 8, false, *d, source, 0);
        }
        match (name, operands) {
            ("movd", [source @ (Register(_, 4) | Operand::Memory(_)), Xmm(d)]) => {
                self.general(op(0x66, 1, 0x6e), false, false, *d, source, 0)
            }
            ("movd", [Xmm(s), target @ (Register(_, 4) | Operand::Memory(_))]) => {
                self.general(op(0x66, 1, 0x7e), false, false, *s, target, 0)
            }
            ("movq" | "movd", [source @ Register(_, 8), Xmm(d)]) => {
                self.general(op(0x66, 1, 0x6e), true, false, *d, source, 0)
            }
            ("movq" | "movd", [Xmm(s), target @ Register(_, 8)]) => {
                self.general(op(0x66, 1, 0x7e), true, false, *s, target, 0)
            }
            ("movq", [source @ (Xmm(_) | Operand::Memory(_)), Xmm(d)]) => {
                self.general(op(0xf3, 1, 0x7e), false, false, *d, source, 0)
            }
            ("movq", [Xmm(s), target @ Operand::Memory(_)]) => {
                self.general(op(0x66, 1, 0xd6), false, false, *s, target, 0)
            }
            ("pmovmskb", [source @ Xmm(_), Register(d, 4)]) => {
                self.general(op(0x66, 1, 0xd7), false, false, *d, source, 0)
            }
            ("movmskps", [source @ Xmm(_), Register(d, 4)]) => {
                self.general(op(0, 1, 0x50), false, false, *d, source, 0)
            }
            ("movmskpd", [source @ Xmm(_), Register(d, 4)]) => {
                self.general(op(0x66, 1, 0x50), false, false, *d, source, 0)
            }
            ("pextrw", [Immediate(at), source @ Xmm(_), Register(d, 4)]) => {
                self.general(op(0x66, 1, 0xc5), false, false, *d, source, 1)?;
                self.code.push(byte_immediate(*at)?);
                Ok(())
            }
            ("pinsrw", [Immediate(at), source @ (Register(_, 4) | Operand::Memory(_)), Xmm(d)]) => {
                self.general(op(0x66, 1, 0xc4), false, false, *d, source, 1)?;
                self.code.push(byte_immediate(*at)?);
                Ok(())
            }
            (
                "pextrb" | "pextrd" | "pextrq" | "extractps",
                [Immediate(at), Xmm(s), target @ (Register(..) | Operand::Memory(_))],
            ) => {
                let (byte, size) = match name {
                    "pextrb" => (0x14, 4),
                    "pextrd" => (0x16, 4),
                    "pextrq" => (0x16, 8),
                    _ => (0x17, 4),
                };
                if matches!(target, Register(_, other) if *other != size) {
                    return Err(Unknown);
                }
                self.general(op(0x66, 3, byte), size == 8, false, *s, target, 1)?;
                self.code.push(byte_immediate(*at)?);
                Ok(())
            }
            (
                "pinsrb" | "pinsrd" | "pinsrq",
                [Immediate(at), source @ (Register(..) | Operand::Memory(_)), Xmm(d)],
            ) => {
                let (byte, size) = match name {
                    "pinsrb" => (0x20, 4),
                    "pinsrd" => (0x22, 4),
                    _ => (0x22, 8),
                };
                if matches!(source, Register(_, other) if *other != size) {
                    return Err(Unknown);
                }
                self.general(op(0x66, 3, byte), size == 8, false, *d, source, 1)?;
                self.code.push(byte_immediate(*at)?);
                Ok(())
            }
            _ => Err(Unknown),
        }
    }

    /// AVX and AVX2 instructions. The name lacks its `v`.
    fn avx(&mut self, name: &str, operands: &[Operand]) -> Result<(), Unknown> {
        let vector = |operand: &Operand| match operand {
            Xmm(n) => Some((*n, false)),
            Ymm(n) => Some((*n, true)),
            _ => None,
        };
        if let ("zeroupper", []) = (name, operands) {
            self.code.extend([0xc5, 0xf8, 0x77]);
            return Ok(());
        }
        if let Some((load, store)) = vector_move(name) {
            return match operands {
                [source, target]
                    if load.byte != 0
                        && vector(target).is_some()
                        && (is_memory(source) || vector(source).is_some()) =>
                {
                    let (d, long) = vector(target).ok_or(Unknown)?;
                    // The scalar moves combine two registers.
                    if vector(source).is_some_and(|(_, other)| other != long)
                        || (vector(source).is_some()
                            && !matches!(load.byte, 0x28 | 0x6f)
                            && !name.starts_with("movup"))
                    {
                        return Err(Unknown);
                    }
                    if matches!(load.byte, 0x12 | 0x16) {
                        return Err(Unknown);
                    }
                    self.vex(load, false, long, d, 0, source, 0)
                }
                [source, target] if store.byte != 0 && is_memory(target) => {
                    let (s, long) = vector(source).ok_or(Unknown)?;
                    self.vex(store, false, long, s, 0, target, 0)
                }
                _ => Err(Unknown),
            };
        }
        if let Some((byte, immediate, field)) = vector_shift(name) {
            return match operands {
                [Immediate(count), source, target] => {
                    let ((_, long), (d, other)) = (
                        vector(source).ok_or(Unknown)?,
                        vector(target).ok_or(Unknown)?,
                    );
                    if long != other {
                        return Err(Unknown);
                    }
                    self.vex(op(0x66, 1, immediate), false, long, field, d, source, 1)?;
                    self.code.push(byte_immediate(*count)?);
                    Ok(())
                }
                [count @ (Xmm(_) | Operand::Memory(_)), source, target] if byte != 0 => {
                    let ((s, long), (d, other)) = (
                        vector(source).ok_or(Unknown)?,
                        vector(target).ok_or(Unknown)?,
                    );
                    if long != other {
                        return Err(Unknown);
                    }
                    self.vex(op(0x66, 1, byte), false, long, d, s, count, 0)
                }
                _ => Err(Unknown),
            };
        }
        let lanes = match name {
            "extracti128" => Some((0x39, true)),
            "extractf128" => Some((0x19, true)),
            "inserti128" => Some((0x38, false)),
            "insertf128" => Some((0x18, false)),
            _ => None,
        };
        if let Some((byte, extract)) = lanes {
            let at = match (extract, operands) {
                (true, [Immediate(at), Ymm(s), target @ (Xmm(_) | Operand::Memory(_))]) => {
                    self.vex(op(0x66, 3, byte), false, true, *s, 0, target, 1)?;
                    at
                }
                (
                    false,
                    [Immediate(at), source @ (Xmm(_) | Operand::Memory(_)), Ymm(s), Ymm(d)],
                ) => {
                    self.vex(op(0x66, 3, byte), false, true, *d, *s, source, 1)?;
                    at
                }
                _ => return Err(Unknown),
            };
            self.code.push(byte_immediate(*at)?);
            return Ok(());
        }
        let permute = match name {
            "perm2i128" => Some(0x46),
            "perm2f128" => Some(0x06),
            "pblendd" => Some(0x02),
            _ => None,
        };
        if let (Some(byte), [Immediate(control), source, second, target]) = (permute, operands) {
            let ((s, long), (d, other)) = (
                vector(second).ok_or(Unknown)?,
                vector(target).ok_or(Unknown)?,
            );
            let same = vector(source).map_or(is_memory(source), |(_, size)| size == long);
            if long != other || !same || (byte != 2 && !long) {
                return Err(Unknown);
            }
            self.vex(op(0x66, 3, byte), false, long, d, s, source, 1)?;
            self.code.push(byte_immediate(*control)?);
            return Ok(());
        }
        let (opcode, shape) = vector_operation(name).ok_or(Unknown)?;
        // Only these take registers of one size.
        let uniform =
            !(opcode.map == 2 && (0x20..=0x35).contains(&opcode.byte) && opcode.byte & 15 < 6)
                && !name.starts_with("cvt");
        let same = |operand: &Operand, long: bool| {
            is_memory(operand) || vector(operand).is_some_and(|(_, other)| other == long)
        };
        match (shape, operands) {
            (Shape::Binary, [source, second, target]) if uniform => {
                let ((s, other), (d, long)) = (
                    vector(second).ok_or(Unknown)?,
                    vector(target).ok_or(Unknown)?,
                );
                if long != other || !same(source, long) {
                    return Err(Unknown);
                }
                // The prefix is shorter if the last register is a low one.
                if let (Some((last, _)), 0..8, true) = (vector(source), s, commutes(opcode)) {
                    if last >= 8 {
                        let source = if long { Ymm(s) } else { Xmm(s) };
                        return self.vex(opcode, false, long, d, last, &source, 0);
                    }
                }
                self.vex(opcode, false, long, d, s, source, 0)
            }
            (Shape::Unary, [source, target]) if uniform => {
                let (d, long) = vector(target).ok_or(Unknown)?;
                if !same(source, long) {
                    return Err(Unknown);
                }
                self.vex(opcode, false, long, d, 0, source, 0)
            }
            (Shape::BinaryImmediate, [Immediate(value), source, second, target]) => {
                let ((s, other), (d, long)) = (
                    vector(second).ok_or(Unknown)?,
                    vector(target).ok_or(Unknown)?,
                );
                if long != other || !same(source, long) {
                    return Err(Unknown);
                }
                self.vex(opcode, false, long, d, s, source, 1)?;
                self.code.push(byte_immediate(*value)?);
                Ok(())
            }
            (Shape::UnaryImmediate, [Immediate(value), source, target]) => {
                let (d, long) = vector(target).ok_or(Unknown)?;
                if !same(source, long) {
                    return Err(Unknown);
                }
                self.vex(opcode, false, long, d, 0, source, 1)?;
                self.code.push(byte_immediate(*value)?);
                Ok(())
            }
            _ => Err(Unknown),
        }
    }

    fn x87(&mut self, name: &str, operands: &[Operand]) -> Result<(), Unknown> {
        let fixed = match name {
            "fchs" => Some([0xd9, 0xe0]),
            "fabs" => Some([0xd9, 0xe1]),
            "fld1" => Some([0xd9, 0xe8]),
            "fldz" => Some([0xd9, 0xee]),
            "fsqrt" => Some([0xd9, 0xfa]),
            "frndint" => Some([0xd9, 0xfc]),
            "fnclex" => Some([0xdb, 0xe2]),
            "fninit" => Some([0xdb, 0xe3]),
            "faddp" => Some([0xde, 0xc1]),
            "fmulp" => Some([0xde, 0xc9]),
            "fxch" => Some([0xd9, 0xc9]),
            _ => None,
        };
        if let (Some(code), []) = (fixed, operands) {
            self.code.extend(code);
            return Ok(());
        }
        let memory = match name {
            "flds" => Some((0xd9, 0)),
            "fldl" => Some((0xdd, 0)),
            "fldt" => Some((0xdb, 5)),
            "fsts" => Some((0xd9, 2)),
            "fstl" => Some((0xdd, 2)),
            "fstps" => Some((0xd9, 3)),
            "fstpl" => Some((0xdd, 3)),
            "fstpt" => Some((0xdb, 7)),
            "filds" => Some((0xdf, 0)),
            "fildl" => Some((0xdb, 0)),
            "fildq" | "fildll" => Some((0xdf, 5)),
            "fistps" => Some((0xdf, 3)),
            "fistpl" => Some((0xdb, 3)),
            "fistpq" | "fistpll" => Some((0xdf, 7)),
            "fldcw" => Some((0xd9, 5)),
            "fnstcw" => Some((0xd9, 7)),
            _ => None,
        };
        if let (Some((byte, field)), [target]) = (memory, operands) {
            if is_memory(target) {
                return self.general(op(0, 0, byte), false, false, field, target, 0);
            }
        }
        let code = match (name, operands) {
            ("fld", [Stack(n)]) => [0xd9, 0xc0 + n],
            ("fxch", [Stack(n)]) => [0xd9, 0xc8 + n],
            ("fst", [Stack(n)]) => [0xdd, 0xd0 + n],
            ("fstp", [Stack(n)]) => [0xdd, 0xd8 + n],
            ("fucomi", [Stack(n), Stack(0)]) => [0xdb, 0xe8 + n],
            ("fcomi", [Stack(n), Stack(0)]) => [0xdb, 0xf0 + n],
            ("fucomip", [Stack(n), Stack(0)]) => [0xdf, 0xe8 + n],
            ("fcomip", [Stack(n), Stack(0)]) => [0xdf, 0xf0 + n],
            _ => return Err(Unknown),
        };
        self.code.extend(code);
        Ok(())
    }

    /// Integer instructions with an operand size.
    fn integer(&mut self, stem: &str, size: u8, operands: &[Operand]) -> Result<(), Unknown> {
        let sized = |operand: &Operand| match operand {
            Register(_, other) => *other == size,
            High(_) => size == 1,
            Operand::Memory(_) => true,
            _ => false,
        };
        let prefix = if size == 2 { 0x66 } else { 0 };
        let wide = size == 8;
        // The opcodes for bytes are one less than for the other sizes.
        let full = u8::from(size != 1);
        let field_of = |operand: &Operand| match operand {
            Register(n, other) if *other == size => Some(*n),
            High(n) if size == 1 => Some(*n),
            _ => None,
        };
        // `%ah` cannot be named together with a prefix.
        if operands.iter().any(|operand| matches!(operand, High(_)))
            && operands.iter().any(|operand| {
                is_low(operand) || matches!(operand, Register(8.., _)) || {
                    let (x, b) = Self::extension_bits(operand);
                    x | b != 0
                }
            })
        {
            return Err(Unknown);
        }
        const ARITHMETIC: [&str; 8] = ["add", "or", "adc", "sbb", "and", "sub", "xor", "cmp"];
        if let Some(number) = ARITHMETIC.iter().position(|name| *name == stem) {
            let number = number as u8;
            return match operands {
                [Immediate(value), target] if sized(target) => {
                    let value = narrow(*value, size)?;
                    if size == 1 {
                        if *target == Register(0, 1) {
                            self.code.extend([number << 3 | 4, value as u8]);
                            return Ok(());
                        }
                        self.general(op(0, 0, 0x80), false, is_low(target), number, target, 1)?;
                        self.code.push(value as u8);
                        return Ok(());
                    }
                    if i8::try_from(value).is_ok() {
                        self.general(op(prefix, 0, 0x83), wide, false, number, target, 1)?;
                        self.code.push(value as u8);
                        return Ok(());
                    }
                    i32::try_from(value).map_err(|_| Unknown)?;
                    let bytes = size.min(4);
                    if matches!(target, Register(0, _)) {
                        if prefix != 0 {
                            self.code.push(prefix);
                        }
                        if wide {
                            self.code.push(0x48);
                        }
                        self.code.push(number << 3 | 5);
                    } else {
                        self.general(op(prefix, 0, 0x81), wide, false, number, target, bytes)?;
                    }
                    self.immediate(value, bytes);
                    Ok(())
                }
                [source, target] if sized(source) && sized(target) => {
                    let low = is_low(source) || is_low(target);
                    if let Some(field) = field_of(source) {
                        self.general(
                            op(prefix, 0, number << 3 | full),
                            wide,
                            low,
                            field,
                            target,
                            0,
                        )
                    } else {
                        let field = field_of(target).ok_or(Unknown)?;
                        self.general(
                            op(prefix, 0, number << 3 | 2 | full),
                            wide,
                            low,
                            field,
                            source,
                            0,
                        )
                    }
                }
                _ => Err(Unknown),
            };
        }
        match (stem, operands) {
            ("mov", [Immediate(value), target @ Register(n, _)]) if sized(target) => {
                if size == 8 {
                    if i32::try_from(*value).is_ok() {
                        self.general(op(0, 0, 0xc7), true, false, 0, target, 4)?;
                        self.immediate(*value, 4);
                    } else {
                        self.code.extend([0x48 | n >> 3, 0xb8 | (n & 7)]);
                        self.immediate(*value, 8);
                    }
                    return Ok(());
                }
                let value = narrow(*value, size)?;
                if prefix != 0 {
                    self.code.push(prefix);
                }
                if *n >= 8 {
                    self.code.push(0x41);
                } else if is_low(target) {
                    self.code.push(0x40);
                }
                self.code
                    .push(if size == 1 { 0xb0 } else { 0xb8 } | (n & 7));
                self.immediate(value, size);
                Ok(())
            }
            ("movabs", [Immediate(value), Register(n, 8)]) => {
                self.code.extend([0x48 | n >> 3, 0xb8 | (n & 7)]);
                self.immediate(*value, 8);
                Ok(())
            }
            ("mov", [Immediate(value), target]) if is_memory(target) => {
                let value = narrow(*value, size)?;
                i32::try_from(value).map_err(|_| Unknown)?;
                let bytes = size.min(4);
                self.general(op(prefix, 0, 0xc6 | full), wide, false, 0, target, bytes)?;
                self.immediate(value, bytes);
                Ok(())
            }
            ("mov" | "test" | "xchg" | "cmpxchg" | "xadd", [source, target])
                if sized(source) && sized(target) =>
            {
                let low = is_low(source) || is_low(target);
                let (opcode, swap) = match stem {
                    "mov" if field_of(source).is_none() => (op(prefix, 0, 0x8a | full), true),
                    "mov" => (op(prefix, 0, 0x88 | full), false),
                    "test" => (op(prefix, 0, 0x84 | full), is_memory(source)),
                    "xchg" => {
                        // Exchanges with %eax have a shorter form.
                        if !is_memory(source) && !is_memory(target) {
                            return Err(Unknown);
                        }
                        (op(prefix, 0, 0x86 | full), is_memory(source))
                    }
                    "cmpxchg" => (op(prefix, 1, 0xb0 | full), false),
                    _ => (op(prefix, 1, 0xc0 | full), false),
                };
                let (register, other) = if swap {
                    (target, source)
                } else {
                    (source, target)
                };
                let field = field_of(register).ok_or(Unknown)?;
                self.general(opcode, wide, low, field, other, 0)
            }
            ("test", [Immediate(value), target]) if sized(target) => {
                let value = narrow(*value, size)?;
                i32::try_from(value).map_err(|_| Unknown)?;
                let bytes = size.min(4);
                if matches!(target, Register(0, _)) {
                    if prefix != 0 {
                        self.code.push(prefix);
                    }
                    if wide {
                        self.code.push(0x48);
                    }
                    self.code.push(0xa8 | full);
                } else {
                    let low = is_low(target);
                    self.general(op(prefix, 0, 0xf6 | full), wide, low, 0, target, bytes)?;
                }
                self.immediate(value, bytes);
                Ok(())
            }
            ("lea", [source, Register(d, other)]) if is_memory(source) && *other == size => {
                self.general(op(prefix, 0, 0x8d), wide, false, *d, source, 0)
            }
            ("imul", [source, Register(d, other)])
                if size > 1 && *other == size && sized(source) =>
            {
                self.general(op(prefix, 1, 0xaf), wide, false, *d, source, 0)
            }
            ("imul", [Immediate(value), rest @ ..]) if size > 1 => {
                let (source, target) = match rest {
                    [target] => (target, target),
                    [source, target] => (source, target),
                    _ => return Err(Unknown),
                };
                let field = field_of(target).ok_or(Unknown)?;
                if !sized(source) {
                    return Err(Unknown);
                }
                let value = narrow(*value, size)?;
                if i8::try_from(value).is_ok() {
                    self.general(op(prefix, 0, 0x6b), wide, false, field, source, 1)?;
                    self.code.push(value as u8);
                } else {
                    i32::try_from(value).map_err(|_| Unknown)?;
                    let bytes = size.min(4);
                    self.general(op(prefix, 0, 0x69), wide, false, field, source, bytes)?;
                    self.immediate(value, bytes);
                }
                Ok(())
            }
            ("not" | "neg" | "mul" | "imul" | "div" | "idiv", [target]) if sized(target) => {
                let field = match stem {
                    "not" => 2,
                    "neg" => 3,
                    "mul" => 4,
                    "imul" => 5,
                    "div" => 6,
                    _ => 7,
                };
                self.general(
                    op(prefix, 0, 0xf6 | full),
                    wide,
                    is_low(target),
                    field,
                    target,
                    0,
                )
            }
            ("inc" | "dec", [target]) if sized(target) => {
                let field = u8::from(stem == "dec");
                self.general(
                    op(prefix, 0, 0xfe | full),
                    wide,
                    is_low(target),
                    field,
                    target,
                    0,
                )
            }
            (
                "rol" | "ror" | "rcl" | "rcr" | "shl" | "sal" | "shr" | "sar",
                [count @ .., target],
            ) if sized(target) && count.len() <= 1 => {
                let field = match stem {
                    "rol" => 0,
                    "ror" => 1,
                    "rcl" => 2,
                    "rcr" => 3,
                    "shl" | "sal" => 4,
                    "shr" => 5,
                    _ => 7,
                };
                let low = is_low(target);
                match count {
                    [] | [Immediate(1)] => {
                        self.general(op(prefix, 0, 0xd0 | full), wide, low, field, target, 0)
                    }
                    [Immediate(value)] => {
                        self.general(op(prefix, 0, 0xc0 | full), wide, low, field, target, 1)?;
                        self.code.push(byte_immediate(*value)?);
                        Ok(())
                    }
                    [Register(1, 1)] => {
                        self.general(op(prefix, 0, 0xd2 | full), wide, low, field, target, 0)
                    }
                    _ => Err(Unknown),
                }
            }
            ("shld" | "shrd", [count, source, target]) if size > 1 && sized(target) => {
                let field = field_of(source).ok_or(Unknown)?;
                let byte = if stem == "shld" { 0xa4 } else { 0xac };
                match count {
                    Immediate(value) => {
                        self.general(op(prefix, 1, byte), wide, false, field, target, 1)?;
                        self.code.push(byte_immediate(*value)?);
                        Ok(())
                    }
                    Register(1, 1) => {
                        self.general(op(prefix, 1, byte | 1), wide, false, field, target, 0)
                    }
                    _ => Err(Unknown),
                }
            }
            ("bt" | "bts" | "btr" | "btc", [source, target]) if size > 1 && sized(target) => {
                let number = match stem {
                    "bt" => 4,
                    "bts" => 5,
                    "btr" => 6,
                    _ => 7,
                };
                if let Immediate(value) = source {
                    self.general(op(prefix, 1, 0xba), wide, false, number, target, 1)?;
                    self.code.push(byte_immediate(*value)?);
                    return Ok(());
                }
                let field = field_of(source).ok_or(Unknown)?;
                self.general(
                    op(prefix, 1, 0x83 | number << 3),
                    wide,
                    false,
                    field,
                    target,
                    0,
                )
            }
            ("bsf" | "bsr" | "popcnt" | "tzcnt" | "lzcnt", [source, target])
                if size > 1 && sized(source) =>
            {
                let field = field_of(target).ok_or(Unknown)?;
                let (repeat, byte) = match stem {
                    "bsf" => (false, 0xbc),
                    "bsr" => (false, 0xbd),
                    "popcnt" => (true, 0xb8),
                    "tzcnt" => (true, 0xbc),
                    _ => (true, 0xbd),
                };
                if repeat && size == 2 {
                    return Err(Unknown);
                }
                let prefix = if repeat { 0xf3 } else { prefix };
                self.general(op(prefix, 1, byte), wide, false, field, source, 0)
            }
            ("bswap", [Register(n, other)]) if size >= 4 && *other == size => {
                let rex = u8::from(wide) << 3 | n >> 3;
                if rex != 0 {
                    self.code.push(0x40 | rex);
                }
                self.code.extend([0x0f, 0xc8 | (n & 7)]);
                Ok(())
            }
            ("push" | "pop", [Register(n, 8)]) => {
                if *n >= 8 {
                    self.code.push(0x41);
                }
                self.code
                    .push(if stem == "push" { 0x50 } else { 0x58 } | (n & 7));
                Ok(())
            }
            ("push", [Immediate(value)]) if size == 8 => {
                if i8::try_from(*value).is_ok() {
                    self.code.extend([0x6a, *value as u8]);
                } else {
                    i32::try_from(*value).map_err(|_| Unknown)?;
                    self.code.push(0x68);
                    self.immediate(*value, 4);
                }
                Ok(())
            }
            ("push", [target]) if size == 8 && is_memory(target) => {
                self.general(op(0, 0, 0xff), false, false, 6, target, 0)
            }
            ("pop", [target]) if size == 8 && is_memory(target) => {
                self.general(op(0, 0, 0x8f), false, false, 0, target, 0)
            }
            _ => Err(Unknown),
        }
    }

    fn extend(&mut self, name: &str, operands: &[Operand]) -> Option<Result<(), Unknown>> {
        let (signed, sizes) = match name.strip_prefix("movs") {
            Some(sizes) => (true, sizes),
            None => (false, name.strip_prefix("movz")?),
        };
        let size = |byte| match byte {
            b'b' => Some(1u8),
            b'w' => Some(2),
            b'l' => Some(4),
            b'q' => Some(8),
            _ => None,
        };
        let [from, to] = sizes.as_bytes() else {
            return None;
        };
        let (from, to) = (size(*from)?, size(*to)?);
        let [source, Register(d, other)] = operands else {
            return None;
        };
        let matches = match source {
            Register(_, size) => *size == from,
            High(_) => from == 1,
            Operand::Memory(_) => true,
            _ => false,
        };
        if *other != to || from >= to || !matches {
            return Some(Err(Unknown));
        }
        let prefix = if to == 2 { 0x66 } else { 0 };
        let opcode = match (signed, from) {
            (true, 1) => op(prefix, 1, 0xbe),
            (true, 2) => op(prefix, 1, 0xbf),
            (true, _) => op(0, 0, 0x63),
            (false, 1) => op(prefix, 1, 0xb6),
            (false, 2) => op(prefix, 1, 0xb7),
            _ => return Some(Err(Unknown)),
        };
        Some(self.general(opcode, to == 8, is_low(source), *d, source, 0))
    }
}

fn fixed(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "ret" | "retq" => &[0xc3],
        "leave" | "leaveq" => &[0xc9],
        "nop" => &[0x90],
        "pause" => &[0xf3, 0x90],
        "hlt" => &[0xf4],
        "int3" => &[0xcc],
        "ud2" => &[0x0f, 0x0b],
        "cpuid" => &[0x0f, 0xa2],
        "rdtsc" => &[0x0f, 0x31],
        "rdtscp" => &[0x0f, 0x01, 0xf9],
        "xgetbv" => &[0x0f, 0x01, 0xd0],
        "syscall" => &[0x0f, 0x05],
        "mfence" => &[0x0f, 0xae, 0xf0],
        "lfence" => &[0x0f, 0xae, 0xe8],
        "sfence" => &[0x0f, 0xae, 0xf8],
        "cwtl" | "cwde" => &[0x98],
        "cltq" | "cdqe" => &[0x48, 0x98],
        "cltd" | "cdq" => &[0x99],
        "cqto" | "cqo" => &[0x48, 0x99],
        "cld" => &[0xfc],
        "std" => &[0xfd],
        "clc" => &[0xf8],
        "stc" => &[0xf9],
        "cmc" => &[0xf5],
        "movsb" => &[0xa4],
        "movsl" => &[0xa5],
        "movsq" => &[0x48, 0xa5],
        "stosb" => &[0xaa],
        "stosl" => &[0xab],
        "stosq" => &[0x48, 0xab],
        "cmpsb" => &[0xa6],
        "scasb" => &[0xae],
        "lodsb" => &[0xac],
        _ => return None,
    })
}

/// Encodes an instruction. A jump whose size depends on the distance is
/// returned instead.
pub(super) fn encode(
    line: &Line<'_>,
    code: &mut Vec<u8>,
    fixups: &mut Vec<Fixup>,
) -> Result<Option<Jump>, Unknown> {
    let name = line.mnemonic;
    if line.operands.is_empty() {
        if let Some(bytes) = fixed(name) {
            code.extend_from_slice(bytes);
            return Ok(None);
        }
    }
    let prefix = match name {
        "lock" => Some(0xf0),
        "rep" | "repe" | "repz" => Some(0xf3),
        "repne" | "repnz" => Some(0xf2),
        _ => None,
    };
    if let Some(prefix) = prefix {
        code.push(prefix);
        if line.operands.is_empty() {
            return Ok(None);
        }
        let (mnemonic, operands) = line
            .operands
            .split_once(char::is_whitespace)
            .unwrap_or((line.operands, ""));
        let rest = Line {
            mnemonic,
            operands: operands.trim(),
        };
        return match encode(&rest, code, fixups)? {
            Some(_) => Err(Unknown),
            None => Ok(None),
        };
    }
    let operands: Vec<Operand> = split_operands(line.operands)
        .into_iter()
        .map(|text| operand(text).ok_or(Unknown))
        .collect::<Result<_, _>>()?;
    let operands = operands.as_slice();
    if let ("jmp" | "jmpq", [Name(target, addend)]) = (name, operands) {
        return Ok(Some((None, target.clone(), *addend)));
    }
    if let (Some(condition), [Name(target, addend)]) =
        (name.strip_prefix('j').and_then(condition), operands)
    {
        return Ok(Some((Some(condition), target.clone(), *addend)));
    }
    let mut encoder = Encoder { code, fixups };
    let done = match (name, operands) {
        ("call" | "callq", [Name(target, addend)]) => {
            let mut fixup = Fixup::new(FixupKind::Call, target, *addend);
            fixup.at = encoder.code.len() + 1;
            encoder.fixups.push(fixup);
            encoder.code.extend([0xe8, 0, 0, 0, 0]);
            Ok(())
        }
        ("call" | "callq" | "jmp" | "jmpq", [Indirect(target)]) => {
            if !matches!(**target, Register(_, 8) | Operand::Memory(_)) {
                return Err(Unknown);
            }
            let field = if name.starts_with('c') { 2 } else { 4 };
            encoder.general(op(0, 0, 0xff), false, false, field, target, 0)
        }
        ("int", [Immediate(value)]) => {
            encoder.code.extend([0xcd, byte_immediate(*value)?]);
            Ok(())
        }
        ("prefetcht0" | "prefetcht1" | "prefetcht2" | "prefetchnta", [target])
            if is_memory(target) =>
        {
            let field = ["prefetchnta", "prefetcht0", "prefetcht1", "prefetcht2"]
                .iter()
                .position(|other| *other == name)
                .ok_or(Unknown)? as u8;
            encoder.general(op(0, 1, 0x18), false, false, field, target, 0)
        }
        ("ldmxcsr" | "stmxcsr" | "clflush", [target]) if is_memory(target) => {
            let field = match name {
                "ldmxcsr" => 2,
                "stmxcsr" => 3,
                _ => 7,
            };
            encoder.general(op(0, 1, 0xae), false, false, field, target, 0)
        }
        ("cmpxchg8b" | "cmpxchg16b", [target]) if is_memory(target) => {
            let wide = name == "cmpxchg16b";
            encoder.general(op(0, 1, 0xc7), wide, false, 1, target, 0)
        }
        ("crc32b" | "crc32w" | "crc32l" | "crc32q", [source, Register(d, _)]) => {
            let (_, size) = suffix(name).ok_or(Unknown)?;
            if size == 2 || !(is_memory(source) || matches!(source, Register(_, n) if *n == size)) {
                return Err(Unknown);
            }
            let opcode = op(0xf2, 2, 0xf0 | u8::from(size != 1));
            encoder.general(opcode, size == 8, is_low(source), *d, source, 0)
        }
        _ => Err(Unknown),
    };
    if done.is_ok() {
        return Ok(None);
    }
    if let (Some(condition), [target]) = (name.strip_prefix("set").and_then(condition), operands) {
        if !(is_memory(target) || matches!(target, Register(_, 1))) {
            return Err(Unknown);
        }
        encoder.general(
            op(0, 1, 0x90 | condition),
            false,
            is_low(target),
            0,
            target,
            0,
        )?;
        return Ok(None);
    }
    if let (Some(rest), [source, Register(d, size @ (2 | 4 | 8))]) =
        (name.strip_prefix("cmov"), operands)
    {
        // A final `l` can be a part of the condition.
        let condition = condition(rest)
            .or_else(|| {
                let (rest, other) = suffix(rest)?;
                (other == *size).then(|| condition(rest))?
            })
            .ok_or(Unknown)?;
        if !(is_memory(source) || matches!(source, Register(_, other) if other == size)) {
            return Err(Unknown);
        }
        let prefix = if *size == 2 { 0x66 } else { 0 };
        encoder.general(
            op(prefix, 1, 0x40 | condition),
            *size == 8,
            false,
            *d,
            source,
            0,
        )?;
        return Ok(None);
    }
    if let Some(result) = encoder.extend(name, operands) {
        return result.map(|()| None);
    }
    if name.starts_with('f') {
        return encoder.x87(name, operands).map(|()| None);
    }
    let vectors = operands
        .iter()
        .any(|operand| matches!(operand, Xmm(_) | Ymm(_)));
    if vectors || name == "vzeroupper" || name.starts_with("cvt") {
        let result = match name.strip_prefix('v') {
            Some(name) => encoder.avx(name, operands),
            None => encoder.sse(name, operands),
        };
        return result.map(|()| None);
    }
    // A load from the global offset table can be turned into an address.
    let mut loaded = None;
    if let ("movq" | "mov", [Operand::Memory(memory), Register(_, 8)]) = (name, operands) {
        if let Some((FixupKind::GotReference(_), symbol)) = &memory.symbol {
            let mut memory = memory.clone();
            memory.symbol = Some((FixupKind::GotLoad(0), symbol.clone()));
            loaded = Some([Operand::Memory(memory), operands[1].clone()]);
        }
    }
    let operands = loaded.as_ref().map_or(operands, |loaded| loaded.as_slice());
    let start = encoder.code.len();
    let fixup_count = encoder.fixups.len();
    if let Some((stem, size)) = suffix(name) {
        if encoder.integer(stem, size, operands).is_ok() {
            return Ok(None);
        }
        encoder.code.truncate(start);
        encoder.fixups.truncate(fixup_count);
    }
    // Without a suffix, a register gives the size. A shift count does not.
    let size = operands
        .last()
        .into_iter()
        .chain(operands.first())
        .find_map(|operand| match operand {
            Register(_, size) => Some(*size),
            High(_) => Some(1),
            _ => None,
        })
        .ok_or(Unknown)?;
    encoder.integer(name, size, operands).map(|()| None)
}

/// Fills space between instructions.
pub(super) fn fill(data: &mut Vec<u8>, mut size: usize) {
    const FILLERS: [&[u8]; 10] = [
        &[0x90],
        &[0x66, 0x90],
        &[0x0f, 0x1f, 0x00],
        &[0x0f, 0x1f, 0x40, 0x00],
        &[0x0f, 0x1f, 0x44, 0x00, 0x00],
        &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        &[0x0f, 0x1f, 0x80, 0x00, 0x00, 0x00, 0x00],
        &[0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    while size > 0 {
        let part = size.min(FILLERS.len());
        data.extend_from_slice(FILLERS[part - 1]);
        size -= part;
    }
}
