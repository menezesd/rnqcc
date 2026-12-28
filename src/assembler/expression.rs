//! Operand lists and constant expressions.

/// Splits at commas that are not inside of brackets or strings.
pub(super) fn split_operands(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    if text.is_empty() {
        return parts;
    }
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (at, byte) in text.bytes().enumerate() {
        if quoted {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

#[derive(Debug, PartialEq)]
pub(super) enum Value {
    Constant(i64),
    Symbol {
        name: String,
        minus: Option<String>,
        addend: i64,
    },
}

/// `1b` or `1f`, a use of the label `1`.
pub(super) fn is_numeric_label(text: &str) -> bool {
    text.strip_suffix(['b', 'f'])
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Sum of symbols and a constant while it is being computed.
#[derive(Default)]
struct Sum {
    plus: Vec<String>,
    minus: Vec<String>,
    constant: i64,
}

impl Sum {
    fn constant(self) -> Option<i64> {
        (self.plus.is_empty() && self.minus.is_empty()).then_some(self.constant)
    }

    fn of(constant: i64) -> Self {
        Self {
            constant,
            ..Self::default()
        }
    }

    fn add(mut self, other: Self) -> Self {
        self.plus.extend(other.plus);
        self.minus.extend(other.minus);
        self.constant = self.constant.wrapping_add(other.constant);
        self
    }

    fn negate(self) -> Self {
        Self {
            plus: self.minus,
            minus: self.plus,
            constant: self.constant.wrapping_neg(),
        }
    }
}

struct Parser<'a> {
    text: &'a str,
}

impl<'a> Parser<'a> {
    fn eat(&mut self, token: &str) -> bool {
        self.text = self.text.trim_start();
        match self.text.strip_prefix(token) {
            Some(rest) => {
                self.text = rest;
                true
            }
            None => false,
        }
    }

    fn sum(&mut self) -> Option<Sum> {
        let mut value = self.product()?;
        loop {
            if self.eat("+") {
                value = value.add(self.product()?);
            } else if self.eat("-") {
                value = value.add(self.product()?.negate());
            } else {
                return Some(value);
            }
        }
    }

    fn product(&mut self) -> Option<Sum> {
        let mut value = self.primary()?;
        loop {
            let operation = ["*", "/", "<<", ">>", "|", "&"]
                .into_iter()
                .find(|operation| self.eat(operation));
            let Some(operation) = operation else {
                return Some(value);
            };
            let left = value.constant()?;
            let right = self.primary()?.constant()?;
            value = Sum::of(match operation {
                "*" => left.wrapping_mul(right),
                "/" => left.checked_div(right)?,
                "<<" => left.checked_shl(u32::try_from(right).ok()?)?,
                ">>" => ((left as u64).checked_shr(u32::try_from(right).ok()?)?) as i64,
                "|" => left | right,
                _ => left & right,
            });
        }
    }

    fn primary(&mut self) -> Option<Sum> {
        if self.eat("(") {
            let value = self.sum()?;
            return self.eat(")").then_some(value);
        }
        if self.eat("-") {
            return Some(self.primary()?.negate());
        }
        if self.eat("+") {
            return self.primary();
        }
        if self.eat("~") {
            return Some(Sum::of(!self.primary()?.constant()?));
        }
        let end = self
            .text
            .find(|c| !super::is_name_char(c))
            .unwrap_or(self.text.len());
        let (word, rest) = self.text.split_at(end);
        if word.is_empty() {
            return None;
        }
        self.text = rest;
        if word.starts_with(|c: char| c.is_ascii_digit()) && !is_numeric_label(word) {
            return number(word).map(Sum::of);
        }
        if word == "." {
            return None;
        }
        Some(Sum {
            plus: vec![word.to_string()],
            ..Sum::default()
        })
    }
}

fn number(word: &str) -> Option<i64> {
    let lower = word.to_ascii_lowercase();
    let value = if let Some(digits) = lower.strip_prefix("0x") {
        u64::from_str_radix(digits, 16)
    } else if let Some(digits) = lower.strip_prefix("0b") {
        u64::from_str_radix(digits, 2)
    } else if lower.len() > 1 && lower.starts_with('0') {
        u64::from_str_radix(&lower[1..], 8)
    } else {
        lower.parse()
    };
    value.ok().map(|value| value as i64)
}

/// Parses a constant, or a sum with at most one symbol and one subtracted
/// symbol.
pub(super) fn parse(text: &str) -> Option<Value> {
    let mut parser = Parser { text };
    let mut sum = parser.sum()?;
    if !parser.text.trim().is_empty() {
        return None;
    }
    if sum.plus.is_empty() && sum.minus.is_empty() {
        return Some(Value::Constant(sum.constant));
    }
    if sum.plus.len() != 1 || sum.minus.len() > 1 {
        return None;
    }
    Some(Value::Symbol {
        name: sum.plus.pop()?,
        minus: sum.minus.pop(),
        addend: sum.constant,
    })
}

pub(super) fn integer(text: &str) -> Option<i64> {
    // Most operands are plain numbers.
    if let Ok(value) = text.parse::<i64>() {
        if !text.trim_start_matches('-').starts_with('0') || value == 0 {
            return Some(value);
        }
    }
    match parse(text)? {
        Value::Constant(value) => Some(value),
        Value::Symbol { .. } => None,
    }
}

pub(super) fn name_and_addend(text: &str) -> Option<(String, i64)> {
    match parse(text)? {
        Value::Symbol {
            name,
            minus: None,
            addend,
        } => Some((name, addend)),
        _ => None,
    }
}
