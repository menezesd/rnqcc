//! Whether control can reach the end of a function body.
//!
//! The walk follows control flow through structured statements and records
//! which labels a reachable `goto` targets. A label found reachable only after
//! its statement was visited needs another pass, so the walk repeats until no
//! new label turns up. Conditions count as unknown unless they are constant.

use crate::types::*;
use std::collections::HashSet;

/// The facts about expressions the walk needs from name resolution.
pub trait ExpressionFacts {
    fn constant_value(&self, exp: &Exp) -> Option<i64>;
    fn is_noreturn(&self, function: &str) -> bool;
}

/// True when some path through `body` runs off its end.
pub fn can_fall_off_end(body: &[BlockItem], facts: &dyn ExpressionFacts) -> bool {
    let mut walk = Walk {
        facts,
        jumped_to: HashSet::new(),
        broken: HashSet::new(),
        continued: HashSet::new(),
        entered_switches: Vec::new(),
        computed_goto: false,
    };
    loop {
        let known = (walk.jumped_to.len(), walk.computed_goto);
        let falls = walk.block(body, true);
        if (walk.jumped_to.len(), walk.computed_goto) == known {
            return falls;
        }
    }
}

struct Walk<'a> {
    facts: &'a dyn ExpressionFacts,
    /// Targets of reachable `goto`s.
    jumped_to: HashSet<&'a str>,
    /// Loops and switches left by a reachable `break`.
    broken: HashSet<&'a str>,
    /// Loops with a reachable `continue`.
    continued: HashSet<&'a str>,
    /// Whether each enclosing switch is reachable, innermost last.
    entered_switches: Vec<bool>,
    /// A reachable computed `goto` may go to any label.
    computed_goto: bool,
}

impl<'a> Walk<'a> {
    fn block(&mut self, items: &'a [BlockItem], entered: bool) -> bool {
        items.iter().fold(entered, |reached, item| match item {
            BlockItem::Statement(stmt) => self.statement(stmt, reached),
            BlockItem::SourceLine(_) | BlockItem::Declaration(_) => reached,
        })
    }

    /// Returns whether the statement can complete normally, given whether it
    /// is entered from above.
    fn statement(&mut self, stmt: &'a Statement, entered: bool) -> bool {
        match stmt {
            Statement::Null | Statement::InlineAsm(_) => entered,
            Statement::Return(_) => false,
            Statement::Expression(exp) => self.expression(exp, entered),
            Statement::Block(items) => self.block(items, entered),
            Statement::If(condition, then_stmt, else_stmt) => {
                let (may_hold, may_fail) = self.outcomes(Some(condition));
                let then_completes = self.statement(then_stmt, entered && may_hold);
                let otherwise = entered && may_fail;
                let else_completes = match else_stmt {
                    Some(else_stmt) => self.statement(else_stmt, otherwise),
                    None => otherwise,
                };
                then_completes || else_completes
            }
            Statement::While {
                condition,
                body,
                label,
            } => self.pre_tested_loop(Some(condition), body, label, entered),
            Statement::For {
                condition,
                body,
                label,
                ..
            } => self.pre_tested_loop(condition.as_ref(), body, label, entered),
            Statement::DoWhile {
                body,
                condition,
                label,
            } => {
                let (_, may_fail) = self.outcomes(Some(condition));
                let completes = self.statement(body, entered);
                let tested = completes || self.continued.contains(label.as_str());
                (tested && may_fail) || self.broken.contains(label.as_str())
            }
            Statement::Switch {
                body, label, cases, ..
            } => {
                self.entered_switches.push(entered);
                // Statements ahead of the first case are skipped.
                let completes = self.statement(body, false);
                self.entered_switches.pop();
                let has_default = cases.iter().any(|case| case.value.is_none());
                completes || self.broken.contains(label.as_str()) || (entered && !has_default)
            }
            Statement::Case { body, .. } | Statement::Default { body, .. } => {
                let selected = self.entered_switches.last().copied().unwrap_or(true);
                self.statement(body, entered || selected)
            }
            Statement::Label(name, body) => {
                let jumped_to = self.computed_goto || self.jumped_to.contains(name.as_str());
                self.statement(body, entered || jumped_to)
            }
            Statement::Break(label) => {
                if entered {
                    self.broken.insert(label);
                }
                false
            }
            Statement::Continue(label) => {
                if entered {
                    self.continued.insert(label);
                }
                false
            }
            Statement::Goto(label) => {
                if entered {
                    self.jumped_to.insert(label);
                }
                false
            }
            Statement::IndirectGoto(_) => {
                self.computed_goto |= entered;
                false
            }
        }
    }

    fn pre_tested_loop(
        &mut self,
        condition: Option<&'a Exp>,
        body: &'a Statement,
        label: &'a str,
        entered: bool,
    ) -> bool {
        let (may_hold, may_fail) = self.outcomes(condition);
        let completes = self.statement(body, entered && may_hold);
        // A label or case inside the body can start the loop midway.
        let tested = entered || completes || self.continued.contains(label);
        (tested && may_fail) || self.broken.contains(label)
    }

    /// Whether a controlling expression may be true and may be false. A
    /// missing one, as in `for (;;)`, is always true.
    fn outcomes(&self, condition: Option<&Exp>) -> (bool, bool) {
        match condition.map(|condition| self.truth(condition)) {
            None => (true, false),
            Some(Some(value)) => (value, !value),
            Some(None) => (true, true),
        }
    }

    /// The truth value of a condition that always has the same one. Looks
    /// through what `assert(0 && "message")` expands to, which is not an
    /// integer constant expression.
    fn truth(&self, exp: &Exp) -> Option<bool> {
        if let Some(value) = self.facts.constant_value(exp) {
            return Some(value != 0);
        }
        match exp {
            Exp::BuiltinExpect(value, _) | Exp::Cast(_, _, value) => self.truth(value),
            Exp::Unary(UnaryOp::LogicalNot, value) => self.truth(value).map(|value| !value),
            Exp::Binary(BinaryOp::LogicalAnd, left, right) => {
                match (self.truth(left), self.truth(right)) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                }
            }
            Exp::Binary(BinaryOp::LogicalOr, left, right) => {
                match (self.truth(left), self.truth(right)) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn expression(&mut self, exp: &'a Exp, entered: bool) -> bool {
        match exp {
            Exp::Unreachable => false,
            Exp::FunctionCall(name, _) | Exp::ImplicitFunctionCall(name, _) => {
                entered && !self.facts.is_noreturn(name)
            }
            Exp::Cast(_, _, inner) => self.expression(inner, entered),
            Exp::Comma(first, second) => {
                let reached = self.expression(first, entered);
                self.expression(second, reached)
            }
            // `assert` and similar macros expand to one of these.
            Exp::Conditional(condition, if_true, if_false) => {
                let (may_hold, may_fail) = self.outcomes(Some(condition));
                let first = self.expression(if_true, entered && may_hold);
                let second = self.expression(if_false, entered && may_fail);
                first || second
            }
            Exp::StatementExpr(items, value, _) => {
                let reached = self.block(items, entered);
                match value {
                    Some(value) => self.expression(value, reached),
                    None => reached,
                }
            }
            _ => entered,
        }
    }
}
