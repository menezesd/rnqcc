//! Width and integer-constant semantics shared by parsing and code generation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BitBuiltinKind {
    Ffs,
    Clz,
    Ctz,
    Clrsb,
    Popcount,
    Parity,
}

impl BitBuiltinKind {
    pub(crate) fn parse(name: &str, ilp32: bool) -> Option<(Self, i64)> {
        let stem = name.strip_prefix("__builtin_")?;
        let (op, width) = if let Some(op) = stem.strip_suffix("ll") {
            (op, 64)
        } else if let Some(op) = stem.strip_suffix('l') {
            (op, if ilp32 { 32 } else { 64 })
        } else {
            (stem, 32)
        };
        let kind = match op {
            "ffs" => Self::Ffs,
            "clz" => Self::Clz,
            "ctz" => Self::Ctz,
            "clrsb" => Self::Clrsb,
            "popcount" => Self::Popcount,
            "parity" => Self::Parity,
            _ => return None,
        };
        Some((kind, width))
    }

    pub(crate) fn evaluate(self, width: i64, value: i64) -> Option<i64> {
        let bits = if width == 32 {
            u64::from(value as u32)
        } else {
            value as u64
        };
        let leading = bits.leading_zeros() - (64 - width as u32);
        Some(i64::from(match self {
            Self::Ffs if bits == 0 => 0,
            Self::Ffs => bits.trailing_zeros() + 1,
            Self::Clz | Self::Ctz if bits == 0 => return None,
            Self::Clz => leading,
            Self::Ctz => bits.trailing_zeros(),
            Self::Clrsb if width == 32 => (bits as i32).leading_ones().max(leading) - 1,
            Self::Clrsb => bits.leading_ones().max(leading) - 1,
            Self::Popcount => bits.count_ones(),
            Self::Parity => bits.count_ones() & 1,
        }))
    }
}
