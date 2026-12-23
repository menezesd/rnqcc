use super::{eval_integer_constant_exp, Values};
use crate::types::*;
use std::collections::HashMap;

// Possible orderings for a pair of integers. Floating operands may be
// unordered, so these masks must never be used for floating comparisons.
const LT: u8 = 1;
const EQ: u8 = 2;
const GT: u8 = 4;
fn relation(op: &BinaryOp) -> Option<u8> {
    use BinaryOp::*;
    Some(match op {
        Equal => EQ,
        NotEqual => LT | GT,
        LessThan => LT,
        GreaterThan => GT,
        LessEqual => LT | EQ,
        GreaterEqual => GT | EQ,
        _ => return None,
    })
}

fn integer(ty: Option<&CType>) -> bool {
    matches!(
        ty,
        Some(
            CType::Int | CType::UInt | CType::Long | CType::ULong | CType::Int128 | CType::UInt128
        )
    )
}

pub(super) fn fold(
    op: &BinaryOp,
    left: &Exp,
    right: &Exp,
    locals: &HashMap<String, CType>,
    known: &Values,
) -> Option<bool> {
    if let (BinaryOp::LessThan, Exp::Var(n), Exp::Var(z)) = (op, left, right) {
        if known.nonnegative.contains(n) && known.zero.contains(z) {
            return Some(false);
        }
    }
    if !matches!(op, BinaryOp::LogicalAnd | BinaryOp::LogicalOr) {
        return None;
    }
    let (Exp::Binary(a_op, a, b), Exp::Binary(b_op, c, d)) = (left, right) else {
        return None;
    };
    let (Exp::Var(x), Exp::Var(y), Exp::Var(u), Exp::Var(v)) =
        (a.as_ref(), b.as_ref(), c.as_ref(), d.as_ref())
    else {
        return guarded_range(op, left, right, locals);
    };
    if !integer(locals.get(x)) || !integer(locals.get(y)) {
        return None;
    }
    let first = relation(a_op)?;
    let mut second = relation(b_op)?;
    if x == v && y == u {
        second = ((second & LT) << 2) | (second & EQ) | ((second & GT) >> 2);
    } else if x != u || y != v {
        return None;
    }
    match op {
        BinaryOp::LogicalAnd if first & second == 0 => Some(false),
        BinaryOp::LogicalOr if first | second == LT | EQ | GT => Some(true),
        _ => None,
    }
}

fn guarded_range(
    op: &BinaryOp,
    left: &Exp,
    right: &Exp,
    locals: &HashMap<String, CType>,
) -> Option<bool> {
    // Determine the possible signed int values on the fallthrough path.
    let Exp::Binary(guard, x, limit) = left else {
        return None;
    };
    let (Exp::Var(name), Exp::Constant(bound)) = (x.as_ref(), limit.as_ref()) else {
        return None;
    };
    if locals.get(name) != Some(&CType::Int) {
        return None;
    }
    let lo = i64::from(i32::MIN);
    let hi = i64::from(i32::MAX);
    let and = matches!(op, BinaryOp::LogicalAnd);
    let range = match (guard, and) {
        (BinaryOp::GreaterThan, true) | (BinaryOp::LessEqual, false) => (bound.checked_add(1)?, hi),
        (BinaryOp::GreaterEqual, true) | (BinaryOp::LessThan, false) => (*bound, hi),
        (BinaryOp::LessThan, true) | (BinaryOp::GreaterEqual, false) => (lo, bound.checked_sub(1)?),
        (BinaryOp::LessEqual, true) | (BinaryOp::GreaterThan, false) => (lo, *bound),
        _ => return None,
    };
    let Exp::Binary(cmp, l, r) = right else {
        return None;
    };
    let (min, max) = interval(l, name, range)?;
    // Restrict the RHS to nonnegative integer constants so usual
    // arithmetic conversions cannot change either operand's order.
    if !integer_bound(r) {
        return None;
    }
    let k = eval_integer_constant_exp(r)?;
    if k < 0 || min < 0 || min > max {
        return None;
    }
    let truth = match cmp {
        BinaryOp::LessThan if max < k => true,
        BinaryOp::LessThan if min >= k => false,
        BinaryOp::LessEqual if max <= k => true,
        BinaryOp::LessEqual if min > k => false,
        BinaryOp::GreaterThan if min > k => true,
        BinaryOp::GreaterThan if max <= k => false,
        BinaryOp::GreaterEqual if min >= k => true,
        BinaryOp::GreaterEqual if max < k => false,
        _ => return None,
    };
    (truth != and).then_some(truth)
}

fn interval(exp: &Exp, name: &str, range: (i64, i64)) -> Option<(i64, i64)> {
    match exp {
        Exp::Var(n) if n == name => Some(range),
        Exp::Cast(CType::UInt | CType::ULong | CType::Long, _, x) => {
            let (a, b) = interval(x, name, range)?;
            (a >= 0 && b <= i64::from(i32::MAX)).then_some((a, b))
        }
        Exp::Binary(op @ (BinaryOp::Sub | BinaryOp::Add), lhs, rhs) => {
            let Exp::Constant(delta) = rhs.as_ref() else {
                return None;
            };
            let (a, b) = interval(lhs, name, range)?;
            let add = if matches!(op, BinaryOp::Sub) {
                delta.checked_neg()?
            } else {
                *delta
            };
            let (a, b) = (a.checked_add(add)?, b.checked_add(add)?);
            (i32::try_from(a).is_ok() && i32::try_from(b).is_ok()).then_some((a, b))
        }
        _ => None,
    }
}

// Unlike integer constant evaluation, the general resolver also accepts
// floating constants by truncating them. Never use those as interval bounds.
fn integer_bound(exp: &Exp) -> bool {
    match exp {
        Exp::Constant(_) | Exp::UIntConstant(_) | Exp::LongConstant(_) | Exp::ULongConstant(_) => {
            true
        }
        Exp::Binary(_, lhs, rhs) => integer_bound(lhs) && integer_bound(rhs),
        Exp::Cast(CType::Int | CType::UInt | CType::Long | CType::ULong, _, inner)
        | Exp::Unary(UnaryOp::Negate | UnaryOp::Complement, inner) => integer_bound(inner),
        _ => false,
    }
}
