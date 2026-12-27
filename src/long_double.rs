//! Keep C long double constants at target precision, including on a host
//! where Rust's f64 cannot represent the source exponent or significand.
use crate::types::{BinaryOp, Target};
use rustc_apfloat::ieee::{Double, Quad, X87DoubleExtended as X87};
use rustc_apfloat::{Float, FloatConvert};

// Quad can represent every binary64 and x87 extended value exactly. Parse
// directly at the target precision to avoid double rounding at halfway cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongDouble(u128);

fn convert<F: Float + FloatConvert<T>, T: Float>(value: F) -> T {
    value.convert(&mut false).value
}

impl LongDouble {
    pub fn parse(text: &str, target: Target) -> Result<Self, String> {
        let value = if target.arch.is_x86() {
            text.parse::<X87>().map(convert::<_, Quad>)
        } else if target.long_double_size() == 8 {
            text.parse::<Double>().map(convert::<_, Quad>)
        } else {
            text.parse::<Quad>()
        };
        value
            .map(|value| Self(value.to_bits()))
            .map_err(|_| format!("invalid long double literal: {text}"))
    }

    pub fn quad_bits(self) -> u128 {
        self.0
    }

    pub fn x87_bits(self) -> u128 {
        convert::<_, X87>(Quad::from_bits(self.0)).to_bits()
    }

    pub fn to_f64(self) -> f64 {
        f64::from_bits(convert::<_, Double>(Quad::from_bits(self.0)).to_bits() as u64)
    }

    pub fn is_zero(self) -> bool {
        Quad::from_bits(self.0).is_zero()
    }

    pub fn negate(self) -> Self {
        Self(self.0 ^ (1 << 127))
    }

    pub fn from_signed(value: i128) -> Self {
        Self(Quad::from_i128(value).value.to_bits())
    }

    pub fn from_unsigned(value: u128) -> Self {
        Self(Quad::from_u128(value).value.to_bits())
    }

    pub fn binary(self, op: &BinaryOp, other: Self, target: Target) -> Option<Self> {
        fn calculate<T: Float>(x: T, op: &BinaryOp, y: T) -> Option<T> {
            Some(
                match op {
                    BinaryOp::Add => x + y,
                    BinaryOp::Sub => x - y,
                    BinaryOp::Mul => x * y,
                    BinaryOp::Div => x / y,
                    _ => return None,
                }
                .value,
            )
        }
        let (left, right) = (Quad::from_bits(self.0), Quad::from_bits(other.0));
        let result = if target.arch.is_x86() {
            convert::<X87, Quad>(calculate(convert(left), op, convert(right))?)
        } else {
            calculate(left, op, right)?
        };
        Some(Self(result.to_bits()))
    }
}

impl From<f64> for LongDouble {
    fn from(value: f64) -> Self {
        Self(convert::<_, Quad>(Double::from_bits(value.to_bits() as u128)).to_bits())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_use_the_significand_and_exponent_of_the_target() {
        let quad = |s| LongDouble::parse(s, Target::aarch64_linux()).unwrap();
        let x87 = |s| LongDouble::parse(s, Target::x86_64_linux()).unwrap();
        assert_eq!(quad("0x1p-16494").quad_bits(), 1);
        assert_eq!(quad("0x1p+16383").quad_bits(), 0x7ffe << 112);
        assert_eq!(
            quad("0x1.0000000000000000000000000001p0").quad_bits(),
            (0x3fff << 112) + 1
        );
        assert_eq!(x87("0x1p-16445").x87_bits(), 1);
        assert_eq!(x87("0x1.0000000000000001p0"), x87("1.0"));
        assert_ne!(quad("1.00000000000000000001"), quad("1.0"));
        assert_eq!(quad("-0.0").quad_bits(), 1 << 127);
    }
}
