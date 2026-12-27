//! Simplifications that need C types, literal formats, or short-circuit structure.
use crate::parse::OptimizationFacts;
use crate::resolve::eval_integer_constant_exp;
use crate::types::*;
use std::collections::{HashMap, HashSet};

mod comparisons;
mod printing;

#[derive(Default)]
struct Summaries {
    globals: HashMap<String, Exp>,
    print_targets: HashSet<String>,
    zero_preserving: HashMap<String, CType>,
    absolute_values: HashSet<String>,
    constant_queries: HashMap<String, Exp>,
    readonly: HashSet<String>,
}

fn single_return(fd: &FunctionDeclaration) -> Option<&Exp> {
    match fd.body.as_deref()? {
        [BlockItem::Statement(Statement::Return(Some(value)))] => Some(value),
        _ => None,
    }
}

// A conservative summary of functions that cannot modify memory. Calls
// themselves are retained, including calls that read global variables.
fn readonly(exp: &Exp, known: &HashSet<String>) -> bool {
    match exp {
        Exp::Var(_)
        | Exp::Constant(_)
        | Exp::LongConstant(_)
        | Exp::UIntConstant(_)
        | Exp::ULongConstant(_)
        | Exp::DoubleConstant(_)
        | Exp::StringLiteral(_) => true,
        Exp::Binary(_, a, b) | Exp::Subscript(a, b) => readonly(a, known) && readonly(b, known),
        Exp::Conditional(c, t, f) => readonly(c, known) && readonly(t, known) && readonly(f, known),
        Exp::FunctionCall(name, _) if name == "__builtin_constant_p" => true,
        Exp::Cast(_, _, a)
        | Exp::Unary(UnaryOp::Negate | UnaryOp::LogicalNot | UnaryOp::Complement, a) => {
            readonly(a, known)
        }
        Exp::FunctionCall(name, args) => {
            known.contains(name) && args.iter().all(|a| readonly(a, known))
        }
        _ => false,
    }
}

pub(crate) fn simplify(program: &mut Program, facts: &OptimizationFacts, library_builtins: bool) {
    let mut summaries = Summaries {
        readonly: facts.readonly_functions.clone(),
        ..Summaries::default()
    };
    let weak: HashSet<_> = program
        .declarations
        .iter()
        .filter_map(|decl| {
            let Declaration::VarDecl(v) = decl else {
                return None;
            };
            match SymbolAttribute::from_marker(&v.name)? {
                (SymbolAttribute::Weak, name) => Some(name.to_owned()),
                _ => None,
            }
        })
        .collect();
    if library_builtins {
        // Ordinary library names may have a strong definition in this unit.
        // In that case use the actual body instead of assuming libm semantics.
        let mut overridden = HashSet::new();
        for decl in &program.declarations {
            let Declaration::FunDecl(fd) = decl else {
                continue;
            };
            // A call synthesized after name resolution needs a visible ABI.
            // Otherwise lowering would treat it as a function pointer.
            if printing::compatible_target(fd) {
                summaries.print_targets.insert(fd.name.clone());
            }
            if !matches!(
                fd.name.as_str(),
                "sin" | "sinf" | "floor" | "floorf" | "fabs" | "fabsf"
            ) {
                continue;
            }
            if fd.body.is_some() && !weak.contains(&fd.name) {
                overridden.insert(fd.name.clone());
            }
            if !fd.variadic
                && matches!(fd.params.as_slice(),[(_,t,_)] if t.is_floating())
                && fd.return_type.is_floating()
            {
                summaries
                    .zero_preserving
                    .insert(fd.name.clone(), fd.return_type);
                if matches!(fd.name.as_str(), "fabs" | "fabsf") {
                    summaries.absolute_values.insert(fd.name.clone());
                }
            }
        }
        for name in overridden {
            summaries.zero_preserving.remove(&name);
            summaries.absolute_values.remove(&name);
        }
    }
    for decl in &program.declarations {
        match decl {
            Declaration::VarDecl(v)
                if facts.readonly_objects.contains(&v.name)
                    && !weak.contains(&v.name)
                    && v.alias.is_none() =>
            {
                if let Some(value) = &v.init {
                    if matches!(
                        (v.var_type, value),
                        (CType::Double, Exp::DoubleConstant(_))
                            | (CType::Int, Exp::Constant(_))
                            | (CType::UInt, Exp::UIntConstant(_))
                            | (CType::Long, Exp::LongConstant(_))
                            | (CType::ULong, Exp::ULongConstant(_))
                    ) {
                        summaries.globals.insert(v.name.clone(), value.clone());
                    }
                }
            }
            Declaration::FunDecl(fd)
                if !fd.variadic
                    && !fd.gnu_inline
                    && !weak.contains(&fd.name)
                    && !facts.volatile_functions.contains(&fd.name) =>
            {
                let Some(value) = single_return(fd) else {
                    continue;
                };
                let [(param, ty, _)] = fd.params.as_slice() else {
                    continue;
                };
                let Exp::FunctionCall(name, args) = value else {
                    continue;
                };
                let [arg] = args.as_slice() else { continue };
                if name == "__builtin_constant_p"
                    && facts.inline_definitions.contains(&fd.name)
                    && *ty == CType::Int
                    && fd.return_type == CType::Int
                {
                    let base = match arg {
                        Exp::Binary(BinaryOp::Add | BinaryOp::Sub, a, _) => a.as_ref(),
                        arg => arg,
                    };
                    if matches!(base, Exp::Var(n) if n==param) {
                        summaries
                            .constant_queries
                            .insert(fd.name.clone(), arg.clone());
                    }
                }
                if summaries.zero_preserving.contains_key(name)
                    && matches!(ty, CType::Float | CType::Double)
                    && matches!(fd.return_type, CType::Float | CType::Double)
                    && matches!(arg,Exp::Var(n) if n==param)
                {
                    summaries
                        .zero_preserving
                        .insert(fd.name.clone(), fd.return_type);
                }
            }
            _ => {}
        }
    }
    // Definitions can follow their callers. Bound the analysis of wrapper chains.
    for _ in 0..8 {
        let previous = summaries.readonly.len();
        for decl in &program.declarations {
            if let Declaration::FunDecl(fd) = decl {
                if !fd.gnu_inline
                    && !weak.contains(&fd.name)
                    && !facts.volatile_functions.contains(&fd.name)
                    && single_return(fd).is_some_and(|value| readonly(value, &summaries.readonly))
                {
                    summaries.readonly.insert(fd.name.clone());
                }
            }
        }
        if previous == summaries.readonly.len() {
            break;
        }
    }
    for decl in &mut program.declarations {
        let Declaration::FunDecl(fd) = decl else {
            continue;
        };
        let Some(body) = &mut fd.body else { continue };
        let volatile = facts.volatile_functions.contains(&fd.name);
        let mut context = Context {
            summaries: &summaries,
            locals: fd
                .params
                .iter()
                .map(|(n, ty, _)| (n.clone(), *ty))
                .collect(),
            arrays: HashMap::new(),
            volatile,
        };
        context.block(body);
    }
}

struct Context<'a> {
    summaries: &'a Summaries,
    locals: HashMap<String, CType>,
    arrays: HashMap<String, CType>,
    volatile: bool,
}

// Straight-line facts are discarded at every control-flow boundary and
// every operation that might write through an alias.
#[derive(Default)]
struct Values {
    constants: HashSet<String>,
    nonnegative: HashSet<String>,
    zero: HashSet<String>,
    stored: Option<(String, i64, Exp)>,
}

fn array_slot(exp: &Exp) -> Option<(&str, i64)> {
    let Exp::Subscript(a, i) = exp else {
        return None;
    };
    let (Exp::Var(name), Exp::Constant(index)) = (a.as_ref(), i.as_ref()) else {
        return None;
    };
    Some((name, *index))
}

impl Context<'_> {
    fn block(&mut self, block: &mut Block) {
        let mut values = Values::default();
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(v)) if v.storage_class.is_none() => {
                    if let Some(FullType::Array { elem, .. }) = &v.decl_full_type {
                        if matches!(elem.as_ref(), FullType::Scalar(CType::Int | CType::UInt)) {
                            self.arrays.insert(v.name.clone(), elem.to_ctype());
                        }
                    } else {
                        self.locals.insert(v.name.clone(), v.var_type);
                    }
                    if let Some(init) = &mut v.init {
                        self.expr(init, &values);
                        if eval_integer_constant_exp(init).is_some() && !self.volatile {
                            values.constants.insert(v.name.clone());
                        } else if !readonly(init, &self.summaries.readonly) {
                            values = Values::default();
                        }
                    }
                }
                BlockItem::Statement(stmt) => {
                    self.statement(stmt, &values);
                    if self.volatile {
                        values = Values::default();
                        continue;
                    }
                    if let Statement::Expression(exp) = stmt {
                        if let Exp::Assign(lhs, rhs) = exp {
                            if let Exp::Var(name) = lhs.as_ref() {
                                if self.locals.contains_key(name) {
                                    if !readonly(rhs, &self.summaries.readonly) {
                                        values = Values::default();
                                    }
                                    values.constants.remove(name);
                                    values.nonnegative.remove(name);
                                    values.zero.remove(name);
                                    if matches!(rhs.as_ref(),Exp::FunctionCall(f,a) if (self.summaries.absolute_values.contains(f) || matches!(f.as_str(),"__builtin_fabs"|"__builtin_fabsf")) && a.len()==1)
                                        && self.locals[name].is_floating()
                                    {
                                        values.nonnegative.insert(name.clone());
                                    }
                                    if matches!(rhs.as_ref(),Exp::DoubleConstant(x) if *x==0.0) {
                                        values.zero.insert(name.clone());
                                    }
                                    continue;
                                }
                            }
                            if let Some((name, index)) = array_slot(lhs) {
                                if let Some(ty) = self.arrays.get(name) {
                                    if matches!(
                                        rhs.as_ref(),
                                        Exp::Constant(_) | Exp::UIntConstant(_)
                                    ) {
                                        values.stored = Some((
                                            name.to_owned(),
                                            index,
                                            Exp::Cast(*ty, None, rhs.clone()),
                                        ));
                                        continue;
                                    }
                                }
                            }
                        }
                        if readonly(exp, &self.summaries.readonly) {
                            continue;
                        }
                        // Constants tracked since their declaration have not
                        // escaped. A call with no address-taking arguments
                        // cannot write them. Forget potentially aliased loads.
                        if let Exp::FunctionCall(_, args) = exp {
                            if args.iter().all(|a| readonly(a, &self.summaries.readonly)) {
                                values.stored = None;
                                values.nonnegative.clear();
                                values.zero.clear();
                                continue;
                            }
                        }
                    }
                    values = Values::default();
                }
                _ => values = Values::default(),
            }
        }
    }

    fn statement(&mut self, stmt: &mut Statement, values: &Values) {
        let empty = Values::default();
        match stmt {
            Statement::Block(block) => self.block(block),
            Statement::Expression(exp) => {
                if !self.summaries.print_targets.is_empty() {
                    if let Some(replacement) =
                        printing::discarded_call(exp, &self.summaries.print_targets)
                    {
                        *exp = replacement;
                        return;
                    }
                }
                self.expr(exp, values);
            }
            Statement::Return(Some(exp)) => self.expr(exp, values),
            Statement::If(cond, yes, no) => {
                self.expr(cond, values);
                self.statement(yes, &empty);
                if let Some(no) = no {
                    self.statement(no, &empty);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Switch { body, .. }
            | Statement::Default { body, .. }
            | Statement::Case { body, .. }
            | Statement::Label(_, body) => self.statement(body, &empty),
            _ => {}
        }
    }

    fn expr(&self, exp: &mut Exp, values: &Values) {
        let empty = Values::default();
        if let Some((name, index)) = array_slot(exp) {
            if let Some((a, i, v)) = &values.stored {
                if name == a && *i == index {
                    *exp = v.clone();
                    return;
                }
            }
        }
        match exp {
            Exp::Cast(_, _, arg) => {
                if let Exp::Var(name) = arg.as_ref() {
                    if let Some(value) = self.summaries.globals.get(name) {
                        **arg = value.clone();
                    }
                }
                self.expr(arg, values);
            }
            Exp::Unary(UnaryOp::LogicalNot | UnaryOp::Negate | UnaryOp::Complement, arg) => {
                self.expr(arg, values)
            }
            Exp::Binary(op, l, r) => {
                let pure =
                    readonly(l, &self.summaries.readonly) && readonly(r, &self.summaries.readonly);
                let env = if pure { values } else { &empty };
                self.expr(l, env);
                self.expr(r, env);
                if !self.volatile {
                    if let Some(result) = comparisons::fold(op, l, r, &self.locals, values) {
                        *exp = Exp::Constant(i64::from(result));
                    }
                }
            }
            Exp::Conditional(c, t, f) => {
                self.expr(c, values);
                self.expr(t, &empty);
                self.expr(f, &empty);
            }
            Exp::Assign(lhs, rhs) if matches!(lhs.as_ref(), Exp::Var(_)) => self.expr(rhs, values),
            Exp::FunctionCall(name, args) => {
                if name == "__builtin_constant_p" {
                    let known =
                        matches!(args.as_slice(),[Exp::Var(n)] if values.constants.contains(n));
                    if known || !matches!(args.as_slice(), [Exp::Var(_)]) {
                        *exp = Exp::Constant(i64::from(known));
                    }
                    return;
                }
                if args.len() == 1 {
                    self.expr(&mut args[0], values);
                    if let Exp::Constant(x) = &args[0] {
                        if let Some(query) = self.summaries.constant_queries.get(name) {
                            let mut specialized = query.clone();
                            match &mut specialized {
                                Exp::Binary(_, a, _) => **a = Exp::Constant(*x),
                                a => *a = Exp::Constant(*x),
                            }
                            if eval_integer_constant_exp(&specialized).is_some() {
                                *exp = Exp::Constant(1);
                                return;
                            }
                        }
                    }
                    if let Some(ty) = self.summaries.zero_preserving.get(name) {
                        // The positive zero result is exact in every rounding mode.
                        // Keep the callee's type for surrounding arithmetic.
                        if matches!(args[0], Exp::Constant(0) | Exp::UIntConstant(0))
                            || matches!(args[0],Exp::DoubleConstant(v) if v.to_bits()==0)
                        {
                            *exp = Exp::Cast(*ty, None, Box::new(Exp::DoubleConstant(0.0)));
                        }
                    }
                } else {
                    for a in args {
                        self.expr(a, &empty);
                    }
                }
            }
            _ => {}
        }
    }
}
