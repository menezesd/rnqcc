use crate::diagnostic::{Diagnostic, DiagnosticKind, Warning, WarningKind};
use crate::types::*;
use indexmap::IndexMap;
use std::collections::HashMap;

type ResolveResult<T> = Result<T, Diagnostic>;

#[derive(Debug, Clone, Copy)]
struct IntegerConstantValue {
    value: i128,
    ctype: CType,
}

impl IntegerConstantValue {
    fn new(value: i128, ctype: CType) -> Self {
        Self { value, ctype }
    }
}

#[derive(Clone)]
struct FunctionSignature {
    return_type: CType,
    return_full_type: Option<FullType>,
    param_full_types: Vec<FullType>,
    variadic: bool,
    old_style: bool,
    noreturn: bool,
}

impl PartialEq for FunctionSignature {
    fn eq(&self, other: &Self) -> bool {
        self.return_type == other.return_type
            && self.return_full_type == other.return_full_type
            && self.param_full_types == other.param_full_types
            && self.variadic == other.variadic
    }
}

impl FunctionSignature {
    fn from_decl(fd: &FunctionDeclaration) -> Self {
        let param_full_types = if fd.param_full_types.is_empty() {
            fd.params
                .iter()
                .map(|(_, t, pi)| FullType::from_decl(*t, *pi, &None))
                .collect()
        } else {
            fd.param_full_types.clone()
        };
        Self {
            return_type: fd.return_type,
            return_full_type: fd.return_full_type.clone(),
            param_full_types,
            variadic: fd.variadic,
            old_style: fd.old_style,
            noreturn: fd.noreturn,
        }
    }

    fn is_old_style_empty(&self) -> bool {
        self.variadic && self.param_full_types.is_empty()
    }

    fn default_promoted_params(&self) -> Vec<FullType> {
        self.param_full_types
            .iter()
            .map(|ft| match ft {
                FullType::Scalar(
                    CType::Bool
                    | CType::Char
                    | CType::SChar
                    | CType::UnsignedPlainChar
                    | CType::UChar
                    | CType::Short
                    | CType::UShort,
                ) => FullType::Scalar(CType::Int),
                FullType::Scalar(CType::Float) => FullType::Scalar(CType::Double),
                other => other.clone(),
            })
            .collect()
    }

    fn old_style_compatible_with_prototype(&self, other: &Self) -> bool {
        self.old_style
            && !other.old_style
            && self.variadic == other.variadic
            && self.default_promoted_params() == other.param_full_types
    }

    fn transparent_equivalent_type(
        ft: &FullType,
        transparent_unions: &HashMap<String, FullType>,
    ) -> FullType {
        if let FullType::Struct(tag) = ft {
            if let Some(member_ft) = transparent_unions.get(tag) {
                return member_ft.clone();
            }
        }
        ft.clone()
    }

    fn transparent_equivalent_params(
        params: &[FullType],
        transparent_unions: &HashMap<String, FullType>,
    ) -> Vec<FullType> {
        params
            .iter()
            .map(|ft| Self::transparent_equivalent_type(ft, transparent_unions))
            .collect()
    }

    fn param_full_types_compatible_with(
        &self,
        other: &Self,
        transparent_unions: &HashMap<String, FullType>,
    ) -> bool {
        self.param_full_types == other.param_full_types
            || Self::transparent_equivalent_params(&self.param_full_types, transparent_unions)
                == Self::transparent_equivalent_params(&other.param_full_types, transparent_unions)
    }

    fn compatible_with(
        &self,
        other: &Self,
        transparent_unions: &HashMap<String, FullType>,
    ) -> bool {
        self.return_type == other.return_type
            && self.return_full_type == other.return_full_type
            && ((self.variadic == other.variadic
                && self.param_full_types_compatible_with(other, transparent_unions))
                || self.is_old_style_empty()
                || other.is_old_style_empty()
                || self.old_style_compatible_with_prototype(other)
                || other.old_style_compatible_with_prototype(self))
    }
}

struct Resolver {
    scopes: Vec<HashMap<String, String>>,
    tag_scopes: Vec<HashMap<String, String>>,
    tag_counter: usize,
    var_counter: usize,
    loop_counter: usize,
    break_labels: Vec<String>,
    continue_labels: Vec<String>,
    functions: HashMap<String, FunctionSignature>,
    var_full_types: HashMap<String, FullType>,
    struct_members: HashMap<String, Vec<MemberDeclaration>>,
    struct_defs: IndexMap<String, StructDef>,
    transparent_unions: HashMap<String, FullType>,
    implicit_functions: HashMap<String, FunctionSignature>,
    defined_labels: Vec<String>,
    goto_targets: Vec<String>,
    function_depth: usize,
    case_counter: usize,
    switch_depth: usize,
    warnings: Vec<Warning>,
}

pub struct ResolveOutput {
    pub program: Program,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Copy)]
enum BlockTerminator {
    Return,
    Break,
    Continue,
    Unreachable,
    NoreturnCall,
}

impl BlockTerminator {
    fn as_str(self) -> &'static str {
        match self {
            BlockTerminator::Return => "return",
            BlockTerminator::Break => "break",
            BlockTerminator::Continue => "continue",
            BlockTerminator::Unreachable => "__builtin_unreachable",
            BlockTerminator::NoreturnCall => "noreturn call",
        }
    }
}

impl Resolver {
    fn new() -> Self {
        Resolver {
            scopes: vec![HashMap::new()],
            tag_scopes: vec![HashMap::new()],
            tag_counter: 0,
            var_counter: 0,
            loop_counter: 0,
            break_labels: Vec::new(),
            continue_labels: Vec::new(),
            functions: HashMap::new(),
            var_full_types: HashMap::new(),
            struct_members: HashMap::new(),
            struct_defs: IndexMap::new(),
            transparent_unions: HashMap::new(),
            implicit_functions: HashMap::new(),
            defined_labels: Vec::new(),
            goto_targets: Vec::new(),
            function_depth: 0,
            case_counter: 0,
            switch_depth: 0,
            warnings: Vec::new(),
        }
    }

    fn warn_unreachable_statement(&mut self, after: BlockTerminator) {
        self.warnings
            .push(Warning::resolve(WarningKind::UnreachableStatement {
                after: after.as_str().to_string(),
            }));
    }

    fn warn_missing_return(&mut self, function: &str) {
        self.warnings
            .push(Warning::resolve(WarningKind::MissingReturn {
                function: function.to_string(),
            }));
    }

    fn warn_negative_shift_count(&mut self) {
        self.warnings
            .push(Warning::resolve(WarningKind::NegativeShiftCount));
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.tag_scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.tag_scopes.pop();
    }

    fn internal_error(message: impl Into<String>) -> Diagnostic {
        Diagnostic::resolve(DiagnosticKind::ResolveError {
            message: message.into(),
        })
    }

    fn current_scope_mut(&mut self) -> ResolveResult<&mut HashMap<String, String>> {
        self.scopes
            .last_mut()
            .ok_or_else(|| Self::internal_error("resolver scope stack is empty"))
    }

    fn current_tag_scope_mut(&mut self) -> ResolveResult<&mut HashMap<String, String>> {
        self.tag_scopes
            .last_mut()
            .ok_or_else(|| Self::internal_error("resolver tag scope stack is empty"))
    }

    fn declare_tag(&mut self, tag: &str) -> ResolveResult<String> {
        let existing = {
            let current = self.current_tag_scope_mut()?;
            current.get(tag).cloned()
        };
        if let Some(existing) = existing {
            return Ok(existing); // Redeclaration in same scope reuses ID
        }
        let unique = format!("{}.tag.{}", tag, self.tag_counter);
        self.tag_counter += 1;
        self.current_tag_scope_mut()?
            .insert(tag.to_string(), unique.clone());
        Ok(unique)
    }

    fn declare_var(&mut self, name: &str) -> ResolveResult<String> {
        if self.current_scope_mut()?.contains_key(name) {
            return Err(Diagnostic::resolve(DiagnosticKind::DuplicateVariable {
                name: name.to_string(),
            }));
        }
        let unique = format!("{}.{}", name, self.var_counter);
        self.var_counter += 1;
        self.current_scope_mut()?
            .insert(name.to_string(), unique.clone());
        Ok(unique)
    }

    fn declare_extern_var(&mut self, name: &str) -> ResolveResult<()> {
        self.current_scope_mut()?
            .insert(name.to_string(), name.to_string());
        Ok(())
    }

    fn declare_global_var(&mut self, name: &str) -> ResolveResult<()> {
        self.scopes
            .first_mut()
            .ok_or_else(|| Self::internal_error("resolver global scope is missing"))?
            .insert(name.to_string(), name.to_string());
        Ok(())
    }

    fn record_var_full_type(&mut self, name: &str, full_type: FullType) {
        self.var_full_types.insert(name.to_string(), full_type);
    }

    fn record_struct_members(&mut self, tag: String, members: Vec<MemberDeclaration>) {
        self.struct_members.insert(tag, members);
    }

    fn record_struct_def(&mut self, declaration: &StructDeclaration) -> ResolveResult<()> {
        let def = StructDef::from_declaration(declaration, &self.struct_defs)
            .map_err(|message| Diagnostic::resolve(DiagnosticKind::ResolveError { message }))?;
        self.struct_defs.insert(declaration.tag.clone(), def);
        Ok(())
    }

    fn declare_block_function(&mut self, name: &str) -> ResolveResult<String> {
        if let Some(existing) = self.current_scope_mut()?.get(name).cloned() {
            return Ok(existing);
        }
        let unique = format!("{}.{}", name, self.var_counter);
        self.var_counter += 1;
        self.current_scope_mut()?
            .insert(name.to_string(), unique.clone());
        Ok(unique)
    }

    fn declare_block_function_prototype(&mut self, name: &str) -> ResolveResult<()> {
        if let Some(existing) = self.current_scope_mut()?.get(name).cloned() {
            if existing == name {
                return Ok(());
            }
            return Err(Diagnostic::resolve(DiagnosticKind::DuplicateVariable {
                name: name.to_string(),
            }));
        }
        self.current_scope_mut()?
            .insert(name.to_string(), name.to_string());
        Ok(())
    }

    fn resolve_tag(&self, tag: &str) -> String {
        for scope in self.tag_scopes.iter().rev() {
            if let Some(unique) = scope.get(tag) {
                return unique.clone();
            }
        }
        // Not found — return as-is (will be caught later)
        tag.to_string()
    }

    fn resolve_or_declare_tag(&mut self, tag: &str) -> String {
        for scope in self.tag_scopes.iter().rev() {
            if let Some(unique) = scope.get(tag) {
                return unique.clone();
            }
        }
        self.declare_tag(tag).unwrap_or_else(|_| tag.to_string())
    }

    fn resolve_var(&self, name: &str) -> ResolveResult<String> {
        for scope in self.scopes.iter().rev() {
            if let Some(unique) = scope.get(name) {
                return Ok(unique.clone());
            }
        }
        // Also check function names (for function-to-pointer decay: &func_name)
        if self.functions.contains_key(name) || name.starts_with("__builtin_") {
            return Ok(name.to_string());
        }
        Err(Diagnostic::resolve(DiagnosticKind::UndeclaredVariable {
            name: name.to_string(),
        }))
    }

    fn declare_implicit_function(&mut self, name: &str) {
        let signature = FunctionSignature {
            return_type: CType::Int,
            return_full_type: None,
            param_full_types: Vec::new(),
            variadic: true,
            old_style: false,
            noreturn: matches!(name, "abort" | "exit" | "_exit"),
        };
        self.functions
            .entry(name.to_string())
            .or_insert_with(|| signature.clone());
        self.implicit_functions
            .entry(name.to_string())
            .or_insert(signature);
    }

    fn record_transparent_union(&mut self, tag: String, members: &[MemberDeclaration]) {
        if let Some(member) = members.first() {
            self.transparent_unions
                .insert(tag, member.member_full_type.clone());
        }
    }

    fn implicit_function_declarations(&self) -> Vec<Declaration> {
        let mut names: Vec<_> = self.implicit_functions.keys().cloned().collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| {
                let signature = self.implicit_functions.get(&name)?;
                Some(Declaration::FunDecl(FunctionDeclaration {
                    name,
                    return_type: signature.return_type,
                    return_ptr_info: None,
                    return_full_type: signature.return_full_type.clone(),
                    params: Vec::new(),
                    param_full_types: signature.param_full_types.clone(),
                    param_vla_bounds: Vec::new(),
                    deprecated_params: Vec::new(),
                    variadic: signature.variadic,
                    zero_fixed_variadic: false,
                    old_style: signature.old_style,
                    noreturn: signature.noreturn,
                    no_instrument_function: false,
                    is_inline: false,
                    body: None,
                    storage_class: None,
                }))
            })
            .collect()
    }

    fn make_loop_label(&mut self) -> String {
        let label = format!("loop.{}", self.loop_counter);
        self.loop_counter += 1;
        label
    }

    fn current_break_label(&self) -> ResolveResult<String> {
        self.break_labels
            .last()
            .cloned()
            .ok_or_else(|| Diagnostic::resolve(DiagnosticKind::BreakOutsideLoopOrSwitch))
    }

    fn current_continue_label(&self) -> ResolveResult<String> {
        self.continue_labels
            .last()
            .cloned()
            .ok_or_else(|| Diagnostic::resolve(DiagnosticKind::ContinueOutsideLoop))
    }

    fn make_case_label(&mut self) -> String {
        let label = format!("case.{}", self.case_counter);
        self.case_counter += 1;
        label
    }

    fn resolve_struct_tags_in_ft(&mut self, ft: FullType) -> FullType {
        match ft {
            FullType::Struct(tag) => FullType::Struct(self.resolve_or_declare_tag(&tag)),
            FullType::Pointer(inner) => {
                FullType::Pointer(Box::new(self.resolve_struct_tags_in_ft(*inner)))
            }
            FullType::Function {
                return_type,
                params,
                variadic,
            } => FullType::Function {
                return_type: Box::new(self.resolve_struct_tags_in_ft(*return_type)),
                params: params
                    .into_iter()
                    .map(|p| self.resolve_struct_tags_in_ft(p))
                    .collect(),
                variadic,
            },
            FullType::Array { elem, size } => FullType::Array {
                elem: Box::new(self.resolve_struct_tags_in_ft(*elem)),
                size,
            },
            other => other,
        }
    }

    fn resolve_exp(&mut self, exp: Exp) -> ResolveResult<Exp> {
        Ok(match exp {
            Exp::Constant(_)
            | Exp::LongConstant(_)
            | Exp::Int128Constant(_)
            | Exp::UIntConstant(_)
            | Exp::ULongConstant(_)
            | Exp::UInt128Constant(_)
            | Exp::DoubleConstant(_)
            | Exp::LongDoubleConstant(_)
            | Exp::ImaginaryIntConstant(_)
            | Exp::ImaginaryDoubleConstant(_)
            | Exp::StringLiteral(_)
            | Exp::WideStringLiteral(_)
            | Exp::Utf16StringLiteral(_)
            | Exp::Utf32StringLiteral(_)
            | Exp::Unreachable
            | Exp::AtomicFence => exp,
            Exp::AtomicOrdered(inner) => Exp::AtomicOrdered(Box::new(self.resolve_exp(*inner)?)),
            Exp::AtomicFetch {
                op,
                ptr,
                arg,
                return_old,
            } => Exp::AtomicFetch {
                op,
                ptr: Box::new(self.resolve_exp(*ptr)?),
                arg: Box::new(self.resolve_exp(*arg)?),
                return_old,
            },
            Exp::AtomicExchange { ptr, value } => Exp::AtomicExchange {
                ptr: Box::new(self.resolve_exp(*ptr)?),
                value: Box::new(self.resolve_exp(*value)?),
            },
            Exp::AtomicCompareExchange {
                ptr,
                expected,
                desired,
            } => Exp::AtomicCompareExchange {
                ptr: Box::new(self.resolve_exp(*ptr)?),
                expected: Box::new(self.resolve_exp(*expected)?),
                desired: Box::new(self.resolve_exp(*desired)?),
            },
            Exp::AtomicCompareSwap {
                ptr,
                expected,
                desired,
                return_old,
            } => Exp::AtomicCompareSwap {
                ptr: Box::new(self.resolve_exp(*ptr)?),
                expected: Box::new(self.resolve_exp(*expected)?),
                desired: Box::new(self.resolve_exp(*desired)?),
                return_old,
            },
            Exp::Subscript(arr, idx) => Exp::Subscript(
                Box::new(self.resolve_exp(*arr)?),
                Box::new(self.resolve_exp(*idx)?),
            ),
            Exp::ArrayInit(elems) => {
                let elems = elems
                    .into_iter()
                    .map(|e| self.resolve_exp(e))
                    .collect::<ResolveResult<Vec<_>>>()?;
                Exp::ArrayInit(elems)
            }
            Exp::DesignatedInit(designators, value) => {
                let designators = designators
                    .into_iter()
                    .map(|designator| match designator {
                        Designator::Field(name) => Ok(Designator::Field(name)),
                        Designator::Index(index) => {
                            Ok(Designator::Index(Box::new(self.resolve_exp(*index)?)))
                        }
                        Designator::IndexRange(start, end) => Ok(Designator::IndexRange(
                            Box::new(self.resolve_exp(*start)?),
                            Box::new(self.resolve_exp(*end)?),
                        )),
                    })
                    .collect::<ResolveResult<Vec<_>>>()?;
                Exp::DesignatedInit(designators, Box::new(self.resolve_exp(*value)?))
            }
            Exp::Var(name) => Exp::Var(self.resolve_var(&name)?),
            Exp::LabelAddress(label) => Exp::LabelAddress(label),
            Exp::Cast(t, ft, inner) => {
                let resolved_ft = ft.map(|f| self.resolve_struct_tags_in_ft(f));
                Exp::Cast(t, resolved_ft, Box::new(self.resolve_exp(*inner)?))
            }
            Exp::Unary(op, inner) => Exp::Unary(op, Box::new(self.resolve_exp(*inner)?)),
            Exp::Binary(op, left, right) => {
                let left = self.resolve_exp(*left)?;
                let right = self.resolve_exp(*right)?;
                if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight)
                    && eval_integer_constant_exp(&right).is_some_and(|count| count < 0)
                {
                    self.warn_negative_shift_count();
                }
                Exp::Binary(op, Box::new(left), Box::new(right))
            }
            Exp::Assign(left, right) => Exp::Assign(
                Box::new(self.resolve_exp(*left)?),
                Box::new(self.resolve_exp(*right)?),
            ),
            Exp::CompoundAssign(op, left, right) => Exp::CompoundAssign(
                op,
                Box::new(self.resolve_exp(*left)?),
                Box::new(self.resolve_exp(*right)?),
            ),
            Exp::Conditional(cond, then_exp, else_exp) => Exp::Conditional(
                Box::new(self.resolve_exp(*cond)?),
                Box::new(self.resolve_exp(*then_exp)?),
                Box::new(self.resolve_exp(*else_exp)?),
            ),
            Exp::BuiltinExpect(value, hints) => Exp::BuiltinExpect(
                Box::new(self.resolve_exp(*value)?),
                hints
                    .into_iter()
                    .map(|arg| self.resolve_exp(arg))
                    .collect::<ResolveResult<Vec<_>>>()?,
            ),
            Exp::FunctionCall(name, args) => {
                let resolved_args = args
                    .into_iter()
                    .map(|a| self.resolve_exp(a))
                    .collect::<ResolveResult<Vec<_>>>()?;
                if name.starts_with("__builtin_") {
                    Exp::FunctionCall(name, resolved_args)
                } else {
                    match self.resolve_var(&name) {
                        Ok(resolved_name) => {
                            if self.functions.contains_key(&resolved_name) {
                                Exp::FunctionCall(resolved_name, resolved_args)
                            } else {
                                Exp::IndirectCall(Box::new(Exp::Var(resolved_name)), resolved_args)
                            }
                        }
                        Err(err)
                            if matches!(err.kind, DiagnosticKind::UndeclaredVariable { .. }) =>
                        {
                            if self.functions.contains_key(&name) {
                                Exp::FunctionCall(name, resolved_args)
                            } else {
                                self.declare_implicit_function(&name);
                                Exp::ImplicitFunctionCall(name, resolved_args)
                            }
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
            Exp::ImplicitFunctionCall(name, args) => {
                let resolved_args = args
                    .into_iter()
                    .map(|a| self.resolve_exp(a))
                    .collect::<ResolveResult<Vec<_>>>()?;
                if !self.functions.contains_key(&name) {
                    self.declare_implicit_function(&name);
                }
                Exp::ImplicitFunctionCall(name, resolved_args)
            }
            Exp::SizeOf(inner) => Exp::SizeOf(Box::new(self.resolve_exp(*inner)?)),
            Exp::SizeOfType(ct, ft) => Exp::SizeOfType(ct, self.resolve_struct_tags_in_ft(ft)),
            Exp::AlignOfType(ft) => Exp::AlignOfType(self.resolve_struct_tags_in_ft(ft)),
            Exp::Dot(inner, member) => Exp::Dot(Box::new(self.resolve_exp(*inner)?), member),
            Exp::Arrow(inner, member) => Exp::Arrow(Box::new(self.resolve_exp(*inner)?), member),
            Exp::Comma(left, right) => Exp::Comma(
                Box::new(self.resolve_exp(*left)?),
                Box::new(self.resolve_exp(*right)?),
            ),
            Exp::StatementExpr(block, result, result_type) => {
                self.push_scope();
                let resolved_block = self.resolve_block(block)?;
                let resolved_result = result
                    .map(|exp| self.resolve_exp(*exp).map(Box::new))
                    .transpose()?;
                self.pop_scope();
                Exp::StatementExpr(
                    resolved_block,
                    resolved_result,
                    result_type.map(|ft| self.resolve_struct_tags_in_ft(ft)),
                )
            }
            Exp::IndirectCall(callee, args) => {
                let resolved_callee = self.resolve_exp(*callee)?;
                let resolved_args = args
                    .into_iter()
                    .map(|a| self.resolve_exp(a))
                    .collect::<ResolveResult<Vec<_>>>()?;
                Exp::IndirectCall(Box::new(resolved_callee), resolved_args)
            }
        })
    }

    fn resolve_statement(&mut self, stmt: Statement) -> ResolveResult<Statement> {
        Ok(match stmt {
            Statement::InlineAsm(mut asm) => {
                for operand in asm.outputs.iter_mut().chain(asm.inputs.iter_mut()) {
                    let expr = std::mem::replace(&mut operand.expr, Exp::Constant(0));
                    operand.expr = self.resolve_exp(expr)?;
                }
                Statement::InlineAsm(asm)
            }
            Statement::Return(exp) => {
                Statement::Return(exp.map(|e| self.resolve_exp(e)).transpose()?)
            }
            Statement::Expression(exp) => Statement::Expression(self.resolve_exp(exp)?),
            Statement::If(cond, then_stmt, else_stmt) => Statement::If(
                self.resolve_exp(cond)?,
                Box::new(self.resolve_statement(*then_stmt)?),
                else_stmt
                    .map(|s| self.resolve_statement(*s).map(Box::new))
                    .transpose()?,
            ),
            Statement::Block(block) => {
                self.push_scope();
                let resolved = self.resolve_block(block)?;
                self.pop_scope();
                Statement::Block(resolved)
            }
            Statement::While {
                condition, body, ..
            } => {
                let label = self.make_loop_label();
                self.break_labels.push(label.clone());
                self.continue_labels.push(label.clone());
                let resolved = Statement::While {
                    condition: self.resolve_exp(condition)?,
                    body: Box::new(self.resolve_statement(*body)?),
                    label,
                };
                self.break_labels.pop();
                self.continue_labels.pop();
                resolved
            }
            Statement::DoWhile {
                body, condition, ..
            } => {
                let label = self.make_loop_label();
                self.break_labels.push(label.clone());
                self.continue_labels.push(label.clone());
                let resolved = Statement::DoWhile {
                    body: Box::new(self.resolve_statement(*body)?),
                    condition: self.resolve_exp(condition)?,
                    label,
                };
                self.break_labels.pop();
                self.continue_labels.pop();
                resolved
            }
            Statement::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                let has_decl = matches!(&*init, ForInit::Declaration(_));
                if has_decl {
                    self.push_scope();
                }
                let resolved_init = match *init {
                    ForInit::Declaration(vd) => ForInit::Declaration(self.resolve_var_decl(vd)?),
                    ForInit::Expression(opt_exp) => {
                        ForInit::Expression(opt_exp.map(|e| self.resolve_exp(e)).transpose()?)
                    }
                };
                let resolved_cond = condition.map(|e| self.resolve_exp(e)).transpose()?;
                let resolved_post = post.map(|e| self.resolve_exp(e)).transpose()?;
                let label = self.make_loop_label();
                self.break_labels.push(label.clone());
                self.continue_labels.push(label.clone());
                let resolved_body = Box::new(self.resolve_statement(*body)?);
                self.break_labels.pop();
                self.continue_labels.pop();
                if has_decl {
                    self.pop_scope();
                }
                Statement::For {
                    init: Box::new(resolved_init),
                    condition: resolved_cond,
                    post: resolved_post,
                    body: resolved_body,
                    label,
                }
            }
            Statement::Break(_) => Statement::Break(self.current_break_label()?),
            Statement::Continue(_) => Statement::Continue(self.current_continue_label()?),
            Statement::Goto(label) => {
                self.goto_targets.push(label.clone());
                Statement::Goto(label)
            }
            Statement::IndirectGoto(exp) => Statement::IndirectGoto(self.resolve_exp(exp)?),
            Statement::Label(name, body) => {
                if self.defined_labels.contains(&name) {
                    return Err(Diagnostic::resolve(DiagnosticKind::DuplicateLabel { name }));
                }
                self.defined_labels.push(name.clone());
                Statement::Label(name, Box::new(self.resolve_statement(*body)?))
            }
            Statement::Switch { control, body, .. } => {
                let label = format!("switch.{}", self.loop_counter);
                self.loop_counter += 1;
                self.break_labels.push(label.clone());
                self.switch_depth += 1;
                let resolved_control = self.resolve_exp(control)?;
                let resolved_body = Box::new(self.resolve_statement(*body)?);
                self.break_labels.pop();
                self.switch_depth -= 1;
                let mut cases = Vec::new();
                collect_cases(
                    &resolved_body,
                    &mut cases,
                    &self.var_full_types,
                    &self.struct_members,
                    &self.struct_defs,
                )?;
                Statement::Switch {
                    control: resolved_control,
                    body: resolved_body,
                    label,
                    cases,
                }
            }
            Statement::Case {
                value,
                end_value,
                body,
                ..
            } => {
                if self.switch_depth == 0 {
                    return Err(Diagnostic::resolve(DiagnosticKind::CaseOutsideSwitch));
                }
                let label = self.make_case_label();
                Statement::Case {
                    value: self.resolve_exp(value)?,
                    end_value: end_value
                        .map(|end_value| self.resolve_exp(end_value))
                        .transpose()?,
                    body: Box::new(self.resolve_statement(*body)?),
                    label,
                }
            }
            Statement::Default { body, .. } => {
                if self.switch_depth == 0 {
                    return Err(Diagnostic::resolve(DiagnosticKind::DefaultOutsideSwitch));
                }
                let label = self.make_case_label();
                Statement::Default {
                    body: Box::new(self.resolve_statement(*body)?),
                    label,
                }
            }
            Statement::Null => Statement::Null,
        })
    }

    fn resolve_var_decl(&mut self, vd: VarDeclaration) -> ResolveResult<VarDeclaration> {
        if vd
            .storage_class
            .as_ref()
            .is_some_and(StorageClass::is_extern)
        {
            self.declare_extern_var(&vd.name)?;
            let resolved_dft = vd
                .decl_full_type
                .map(|ft| self.resolve_struct_tags_in_ft(ft));
            return Ok(VarDeclaration {
                decl_full_type: resolved_dft,
                ..vd
            });
        }
        let unique_name = if vd.name.starts_with("__rnqcc_vla_bound_")
            || vd.name.starts_with("__rnqcc_param_vla_bound_")
        {
            self.current_scope_mut()?
                .insert(vd.name.clone(), vd.name.clone());
            vd.name.clone()
        } else {
            self.declare_var(&vd.name)?
        };
        let init = vd.init.map(|e| self.resolve_exp(e)).transpose()?;
        let cleanup = match vd.cleanup {
            Some(name) => match self.resolve_exp(Exp::Var(name))? {
                Exp::Var(resolved) => Some(resolved),
                _ => None,
            },
            None => None,
        };
        let dynamic_size = vd
            .dynamic_size
            .map(|e| self.resolve_exp(*e).map(Box::new))
            .transpose()?;
        let resolved_dft = vd
            .decl_full_type
            .map(|ft| self.resolve_struct_tags_in_ft(ft));
        if let Some(ft) = resolved_dft.clone() {
            self.record_var_full_type(&unique_name, ft);
        }
        Ok(VarDeclaration {
            name: unique_name,
            var_type: vd.var_type,
            ptr_info: vd.ptr_info,
            array_dims: vd.array_dims,
            decl_full_type: resolved_dft,
            dynamic_size,
            init,
            storage_class: vd.storage_class,
            alignment: vd.alignment,
            alias: vd.alias,
            cleanup,
        })
    }

    fn resolve_block(&mut self, block: Block) -> ResolveResult<Block> {
        let mut resolved = Vec::with_capacity(block.len());
        let mut unreachable_after = None;

        for item in block {
            let resolved_item = match item {
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    BlockItem::Declaration(Declaration::VarDecl(self.resolve_var_decl(vd)?))
                }
                BlockItem::Declaration(Declaration::FunDecl(fd)) => {
                    let original_name = fd.name.clone();
                    if fd.body.is_none() {
                        let signature = FunctionSignature::from_decl(&fd);
                        if let Some(existing) = self.functions.get(&original_name) {
                            if !existing.compatible_with(&signature, &self.transparent_unions) {
                                return Err(Diagnostic::resolve(
                                    DiagnosticKind::ConflictingFunctionParameterCount {
                                        name: original_name,
                                    },
                                ));
                            }
                        }
                        self.functions.insert(original_name, signature);
                        self.declare_block_function_prototype(&fd.name)?;
                        BlockItem::Declaration(Declaration::FunDecl(self.resolve_function(fd)?))
                    } else {
                        let unique_name = self.declare_block_function(&original_name)?;
                        let mut fd = fd;
                        fd.name = unique_name.clone();
                        let signature = FunctionSignature::from_decl(&fd);
                        if let Some(existing) = self.functions.get(&unique_name) {
                            if !existing.compatible_with(&signature, &self.transparent_unions) {
                                return Err(Diagnostic::resolve(
                                    DiagnosticKind::ConflictingFunctionParameterCount {
                                        name: original_name,
                                    },
                                ));
                            }
                        }
                        let mut signature = signature;
                        signature.noreturn = signature.noreturn
                            || self
                                .functions
                                .get(&unique_name)
                                .is_some_and(|existing| existing.noreturn);
                        self.functions.insert(unique_name, signature);
                        BlockItem::Declaration(Declaration::FunDecl(self.resolve_function(fd)?))
                    }
                }
                BlockItem::Declaration(Declaration::StructDecl(sd)) => {
                    let unique_tag = self.declare_tag(&sd.tag)?;
                    if sd.is_union && sd.transparent_union {
                        self.record_transparent_union(sd.tag.clone(), &sd.members);
                        self.record_transparent_union(unique_tag.clone(), &sd.members);
                    }
                    let resolved_members: Vec<MemberDeclaration> = sd
                        .members
                        .into_iter()
                        .map(|m| {
                            let resolved_ft = self.resolve_struct_tags_in_ft(m.member_full_type);
                            MemberDeclaration {
                                name: m.name,
                                member_type: m.member_type,
                                member_full_type: resolved_ft,
                                bit_width: m.bit_width,
                                flexible_array: m.flexible_array,
                                alignment: m.alignment,
                                packed: m.packed,
                            }
                        })
                        .collect();
                    self.record_struct_members(unique_tag.clone(), resolved_members.clone());
                    let resolved_decl = StructDeclaration {
                        tag: unique_tag,
                        members: resolved_members,
                        is_union: sd.is_union,
                        transparent_union: sd.transparent_union,
                        packed: sd.packed,
                        alignment: sd.alignment,
                        reverse_storage_order: sd.reverse_storage_order,
                    };
                    self.record_struct_def(&resolved_decl)?;
                    BlockItem::Declaration(Declaration::StructDecl(resolved_decl))
                }
                BlockItem::Declaration(Declaration::TypedefDecl) => {
                    BlockItem::Declaration(Declaration::TypedefDecl)
                }
                BlockItem::Statement(stmt) => {
                    let is_label_entry = matches!(
                        &stmt,
                        Statement::Label(_, _) | Statement::Case { .. } | Statement::Default { .. }
                    );
                    if let Some(after) = unreachable_after {
                        if is_label_entry {
                            unreachable_after = None;
                        } else if !matches!(&stmt, Statement::Null) {
                            // Defensive breaks and fallback returns are common
                            // after a return; Clang suppresses these too.
                            if !(matches!(after, BlockTerminator::Return)
                                && matches!(&stmt, Statement::Break(_) | Statement::Return(_)))
                            {
                                self.warn_unreachable_statement(after);
                            }
                            unreachable_after = None;
                        }
                    }
                    BlockItem::Statement(self.resolve_statement(stmt)?)
                }
            };

            unreachable_after = match &resolved_item {
                BlockItem::Statement(Statement::Return(_)) => Some(BlockTerminator::Return),
                BlockItem::Statement(Statement::Break(_)) => Some(BlockTerminator::Break),
                BlockItem::Statement(Statement::Continue(_)) => Some(BlockTerminator::Continue),
                BlockItem::Statement(Statement::Expression(Exp::Unreachable)) => {
                    Some(BlockTerminator::Unreachable)
                }
                BlockItem::Statement(Statement::Expression(
                    Exp::FunctionCall(name, _) | Exp::ImplicitFunctionCall(name, _),
                )) if self.functions.get(name).is_some_and(|sig| sig.noreturn) => {
                    Some(BlockTerminator::NoreturnCall)
                }
                BlockItem::Statement(Statement::Label(_, _))
                | BlockItem::Statement(Statement::Case { .. })
                | BlockItem::Statement(Statement::Default { .. }) => None,
                _ => unreachable_after,
            };
            resolved.push(resolved_item);
        }

        Ok(resolved)
    }

    fn resolve_function(
        &mut self,
        func: FunctionDeclaration,
    ) -> ResolveResult<FunctionDeclaration> {
        let name = func.name.clone();
        let has_body = func.body.is_some();
        self.resolve_function_inner(func).map_err(|mut err| {
            if has_body && !err.message.contains("in function '") {
                err.message = format!("in function '{name}': {}", err.message);
            }
            err
        })
    }

    fn resolve_function_inner(
        &mut self,
        func: FunctionDeclaration,
    ) -> ResolveResult<FunctionDeclaration> {
        match func.body {
            None => {
                // Resolve struct tags in prototypes too
                let resolved_rft = func
                    .return_full_type
                    .map(|ft| self.resolve_struct_tags_in_ft(ft));
                let resolved_pfts: Vec<FullType> = func
                    .param_full_types
                    .into_iter()
                    .map(|ft| self.resolve_struct_tags_in_ft(ft))
                    .collect();
                Ok(FunctionDeclaration {
                    return_full_type: resolved_rft,
                    param_full_types: resolved_pfts,
                    ..func
                })
            }
            Some(body) => {
                let resolved_rft = func
                    .return_full_type
                    .clone()
                    .map(|ft| self.resolve_struct_tags_in_ft(ft));
                let resolved_pfts: Vec<FullType> = func
                    .param_full_types
                    .clone()
                    .into_iter()
                    .map(|ft| self.resolve_struct_tags_in_ft(ft))
                    .collect();
                self.push_scope();
                let saved_defined_labels = std::mem::take(&mut self.defined_labels);
                let saved_goto_targets = std::mem::take(&mut self.goto_targets);
                self.function_depth += 1;
                let mut resolved_params = Vec::new();
                let mut resolved_param_names = std::collections::HashMap::new();
                for (idx, (name, ptype, pi)) in func.params.iter().enumerate() {
                    let resolved_name = self.declare_var(name)?;
                    resolved_param_names.insert(name.clone(), resolved_name.clone());
                    let param_full_type = resolved_pfts
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| FullType::from_decl(*ptype, *pi, &None));
                    self.record_var_full_type(&resolved_name, param_full_type);
                    resolved_params.push((resolved_name, *ptype, *pi));
                }
                let deprecated_params = func
                    .deprecated_params
                    .into_iter()
                    .map(|param| DeprecatedParam {
                        name: resolved_param_names
                            .get(&param.name)
                            .cloned()
                            .unwrap_or(param.name),
                        message: param.message,
                    })
                    .collect();
                let resolved_body = self.resolve_block(body)?;
                if func.name != "main"
                    && func.return_type != CType::Void
                    && !block_guarantees_return(&resolved_body, &self.functions)
                {
                    self.warn_missing_return(&func.name);
                }
                self.pop_scope();
                for target in &self.goto_targets {
                    if !self.defined_labels.contains(target) && self.function_depth == 1 {
                        return Err(Diagnostic::resolve(DiagnosticKind::UndefinedGotoLabel {
                            name: target.clone(),
                        }));
                    }
                }
                self.function_depth -= 1;
                self.defined_labels = saved_defined_labels;
                self.goto_targets = saved_goto_targets;
                Ok(FunctionDeclaration {
                    name: func.name,
                    return_type: func.return_type,
                    return_ptr_info: func.return_ptr_info,
                    return_full_type: resolved_rft,
                    params: resolved_params,
                    body: Some(resolved_body),
                    storage_class: func.storage_class,
                    param_full_types: resolved_pfts,
                    param_vla_bounds: func.param_vla_bounds,
                    deprecated_params,
                    variadic: func.variadic,
                    zero_fixed_variadic: func.zero_fixed_variadic,
                    old_style: func.old_style,
                    noreturn: func.noreturn,
                    no_instrument_function: func.no_instrument_function,
                    is_inline: func.is_inline,
                })
            }
        }
    }
}

fn collect_cases(
    stmt: &Statement,
    cases: &mut Vec<SwitchCase>,
    var_full_types: &HashMap<String, FullType>,
    struct_members: &HashMap<String, Vec<MemberDeclaration>>,
    struct_defs: &IndexMap<String, StructDef>,
) -> ResolveResult<()> {
    match stmt {
        Statement::Case {
            value,
            end_value,
            body,
            label,
        } => {
            let val = eval_integer_constant_value_with_type_context(
                value,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .map(switch_case_value_from_integer_constant)
            .ok_or_else(|| Diagnostic::resolve(DiagnosticKind::NonConstantCaseValue))?;
            let end_val = if let Some(end_value) = end_value {
                Some(
                    eval_integer_constant_value_with_type_context(
                        end_value,
                        var_full_types,
                        struct_members,
                        struct_defs,
                    )
                    .map(switch_case_value_from_integer_constant)
                    .ok_or_else(|| Diagnostic::resolve(DiagnosticKind::NonConstantCaseValue))?,
                )
            } else {
                None
            };
            cases.push(SwitchCase {
                value: Some(val),
                end_value: end_val,
                label: label.clone(),
            });
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?;
        }
        Statement::Default { body, label } => {
            cases.push(SwitchCase {
                value: None,
                end_value: None,
                label: label.clone(),
            });
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?;
        }
        Statement::Block(items) => {
            for item in items {
                if let BlockItem::Statement(s) = item {
                    collect_cases(s, cases, var_full_types, struct_members, struct_defs)?;
                }
            }
        }
        Statement::If(_, then_s, else_s) => {
            collect_cases(then_s, cases, var_full_types, struct_members, struct_defs)?;
            if let Some(e) = else_s {
                collect_cases(e, cases, var_full_types, struct_members, struct_defs)?;
            }
        }
        Statement::While { body, .. } => {
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?
        }
        Statement::DoWhile { body, .. } => {
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?
        }
        Statement::For { body, .. } => {
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?
        }
        Statement::Label(_, body) => {
            collect_cases(body, cases, var_full_types, struct_members, struct_defs)?
        }
        Statement::Switch { .. } => {}
        _ => {}
    }
    Ok(())
}

fn block_guarantees_return(
    block: &[BlockItem],
    functions: &HashMap<String, FunctionSignature>,
) -> bool {
    block.iter().rev().any(|item| match item {
        BlockItem::Statement(stmt) => statement_guarantees_return(stmt, functions),
        _ => false,
    })
}

fn statement_guarantees_return(
    stmt: &Statement,
    functions: &HashMap<String, FunctionSignature>,
) -> bool {
    match stmt {
        Statement::Return(_) => true,
        Statement::Expression(Exp::Unreachable) => true,
        Statement::Expression(Exp::FunctionCall(name, _) | Exp::ImplicitFunctionCall(name, _)) => {
            functions.get(name).is_some_and(|sig| sig.noreturn)
        }
        Statement::Block(block) => block_guarantees_return(block, functions),
        Statement::If(_, then_stmt, Some(else_stmt)) => {
            statement_guarantees_return(then_stmt, functions)
                && statement_guarantees_return(else_stmt, functions)
        }
        Statement::Label(_, body)
        | Statement::Case { body, .. }
        | Statement::Default { body, .. } => statement_guarantees_return(body, functions),
        // A loop with no condition (or a constant true one) that is never
        // broken out of can only be left through a return.
        Statement::While {
            condition,
            body,
            label,
        } => {
            eval_integer_constant_exp(condition).is_some_and(|value| value != 0)
                && !statement_breaks_to(body, label)
        }
        Statement::For {
            condition,
            body,
            label,
            ..
        } => {
            condition.as_ref().is_none_or(|condition| {
                eval_integer_constant_exp(condition).is_some_and(|value| value != 0)
            }) && !statement_breaks_to(body, label)
        }
        // The body runs at least once: if it always returns (the
        // `do { ...; return x; } while (0)` macro idiom) the loop cannot
        // complete.
        Statement::DoWhile {
            body,
            condition,
            label,
        } => {
            !statement_breaks_to(body, label)
                && (eval_integer_constant_exp(condition).is_some_and(|value| value != 0)
                    || statement_guarantees_return(body, functions))
        }
        // A switch with a default whose final statement returns, and that is
        // never broken out of, cannot fall off its end.
        Statement::Switch {
            body, label, cases, ..
        } => {
            cases.iter().any(|case| case.value.is_none())
                && match body.as_ref() {
                    Statement::Block(block) => {
                        switch_block_guarantees_return(block, label, functions)
                    }
                    other => {
                        !statement_breaks_to(other, label)
                            && statement_guarantees_return(other, functions)
                    }
                }
        }
        _ => false,
    }
}

/// Track reachable top-level case bodies, ignoring statements after a return
/// until another label provides an entry point. Nested labels make this simple
/// analysis inconclusive, so retain the warning in that case.
fn switch_block_guarantees_return(
    block: &[BlockItem],
    label: &str,
    functions: &HashMap<String, FunctionSignature>,
) -> bool {
    fn has_nested_label(stmt: &Statement) -> bool {
        match stmt {
            Statement::Label(_, _) | Statement::Case { .. } | Statement::Default { .. } => true,
            Statement::Block(items) => items.iter().any(|item| match item {
                BlockItem::Statement(stmt) => has_nested_label(stmt),
                _ => false,
            }),
            Statement::If(_, then_stmt, else_stmt) => {
                has_nested_label(then_stmt)
                    || else_stmt
                        .as_ref()
                        .is_some_and(|stmt| has_nested_label(stmt))
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. } => has_nested_label(body),
            // Cases in a nested switch belong to that switch.
            Statement::Switch { .. } => false,
            _ => false,
        }
    }
    let mut terminated = false;
    for item in block {
        let BlockItem::Statement(stmt) = item else {
            continue;
        };
        let inner = match stmt {
            Statement::Case { body, .. }
            | Statement::Default { body, .. }
            | Statement::Label(_, body) => body.as_ref(),
            other => other,
        };
        if has_nested_label(inner) {
            return false;
        }
        if matches!(
            stmt,
            Statement::Case { .. } | Statement::Default { .. } | Statement::Label(_, _)
        ) {
            terminated = false;
        }
        if !terminated {
            if statement_breaks_to(stmt, label) {
                return false;
            }
            terminated = statement_guarantees_return(stmt, functions);
        }
    }
    terminated
}

/// True when `stmt` contains a `break` that targets the statement named `label`.
fn statement_breaks_to(stmt: &Statement, label: &str) -> bool {
    match stmt {
        Statement::Break(target) => target == label,
        Statement::If(_, then_stmt, else_stmt) => {
            statement_breaks_to(then_stmt, label)
                || else_stmt
                    .as_ref()
                    .is_some_and(|else_stmt| statement_breaks_to(else_stmt, label))
        }
        Statement::Block(block) => block.iter().any(|item| match item {
            BlockItem::Statement(stmt) => statement_breaks_to(stmt, label),
            _ => false,
        }),
        Statement::While { body, .. }
        | Statement::DoWhile { body, .. }
        | Statement::For { body, .. }
        | Statement::Switch { body, .. }
        | Statement::Label(_, body)
        | Statement::Case { body, .. }
        | Statement::Default { body, .. } => statement_breaks_to(body, label),
        _ => false,
    }
}

fn eval_integer_constant_exp(exp: &Exp) -> Option<i64> {
    eval_integer_constant_value(exp).and_then(|constant| i64::try_from(constant.value).ok())
}

fn switch_case_value_from_integer_constant(value: IntegerConstantValue) -> SwitchCaseValue {
    SwitchCaseValue {
        value: value.value,
        ctype: value.ctype,
    }
}

fn integer_constant_target_unsigned(ctype: CType) -> bool {
    matches!(
        ctype,
        CType::Bool
            | CType::UnsignedPlainChar
            | CType::UChar
            | CType::UShort
            | CType::UInt
            | CType::ULong
            | CType::UInt128
    )
}

fn cast_integer_constant(value: IntegerConstantValue, target: CType) -> IntegerConstantValue {
    let converted = match target {
        CType::Char | CType::SChar => value.value as i8 as i128,
        CType::UnsignedPlainChar | CType::UChar => value.value as u8 as i128,
        CType::Short => value.value as i16 as i128,
        CType::UShort => value.value as u16 as i128,
        CType::Bool => (value.value != 0) as i128,
        CType::Int => value.value as i32 as i128,
        CType::UInt => value.value as u32 as i128,
        CType::Long => value.value as i64 as i128,
        CType::ULong => value.value as u64 as i128,
        CType::Int128 => value.value,
        CType::UInt128 => value.value as u128 as i128,
        _ => value.value,
    };
    IntegerConstantValue::new(
        converted,
        if integer_constant_target_unsigned(target) {
            target
        } else {
            target.promote()
        },
    )
}

fn unsigned_integer_constant_value(value: IntegerConstantValue, ctype: CType) -> u128 {
    if ctype.size() <= CType::UInt.size() {
        value.value as u32 as u128
    } else if ctype.size() <= CType::ULong.size() {
        value.value as u64 as u128
    } else {
        value.value as u128
    }
}

fn integer_constant_from_unsigned(value: u128, ctype: CType) -> i128 {
    if ctype.size() <= CType::UInt.size() {
        value as u32 as i128
    } else if ctype.size() <= CType::ULong.size() {
        value as u64 as i128
    } else {
        value as i128
    }
}

fn binary_constant_operand_type(op: &BinaryOp, left: CType, right: CType) -> CType {
    if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) {
        left.promote()
    } else {
        CType::common(left, right)
    }
}

fn binary_constant_result_type(op: &BinaryOp, operand_type: CType) -> CType {
    match op {
        BinaryOp::LogicalAnd
        | BinaryOp::LogicalOr
        | BinaryOp::Equal
        | BinaryOp::NotEqual
        | BinaryOp::LessThan
        | BinaryOp::GreaterThan
        | BinaryOp::LessEqual
        | BinaryOp::GreaterEqual => CType::Int,
        _ => operand_type,
    }
}

fn integer_constant_expression_type(exp: &Exp) -> Option<CType> {
    match exp {
        Exp::Constant(_) => Some(CType::Int),
        Exp::LongConstant(_) => Some(CType::Long),
        Exp::UIntConstant(_) => Some(CType::UInt),
        Exp::ULongConstant(_) => Some(CType::ULong),
        Exp::Int128Constant(_) => Some(CType::Int128),
        Exp::UInt128Constant(_) => Some(CType::UInt128),
        Exp::SizeOf(_) | Exp::SizeOfType(_, _) | Exp::AlignOfType(_) => Some(CType::ULong),
        Exp::Cast(ctype, full, _) => Some(full.as_ref().map_or(*ctype, FullType::to_ctype)),
        Exp::Unary(UnaryOp::Negate | UnaryOp::Complement, inner) => {
            Some(integer_constant_expression_type(inner)?.promote())
        }
        Exp::Unary(UnaryOp::LogicalNot, _) => Some(CType::Int),
        Exp::Binary(op, left, right) => {
            let left = integer_constant_expression_type(left)?;
            let right = integer_constant_expression_type(right)?;
            Some(binary_constant_result_type(
                op,
                binary_constant_operand_type(op, left, right),
            ))
        }
        Exp::Conditional(_, then_exp, else_exp) => Some(CType::common(
            integer_constant_expression_type(then_exp)?,
            integer_constant_expression_type(else_exp)?,
        )),
        _ => None,
    }
}

fn constant_type_size(ft: &FullType) -> Option<usize> {
    match ft {
        FullType::Struct(_) => None,
        FullType::Array { size, .. } if *size == VLA_STATIC_SCALE_FALLBACK => None,
        FullType::Array { elem, size } => constant_type_size(elem)?.checked_mul(*size),
        FullType::Vector { elem, lanes, .. } => constant_type_size(elem)?.checked_mul(*lanes),
        _ => Some(ft.byte_size()),
    }
}

fn constant_type_alignment(ft: &FullType) -> Option<usize> {
    match ft {
        FullType::Struct(_) => None,
        FullType::Array { elem, .. } => constant_type_alignment(elem),
        FullType::Vector { elem, .. } => constant_type_alignment(elem),
        _ => Some(ft.alignment()),
    }
}

fn expression_full_type_with_context(
    exp: &Exp,
    var_full_types: &HashMap<String, FullType>,
    struct_members: &HashMap<String, Vec<MemberDeclaration>>,
) -> Option<FullType> {
    match exp {
        Exp::Var(name) => var_full_types.get(name).cloned(),
        Exp::Constant(_) => Some(FullType::Scalar(CType::Int)),
        Exp::LongConstant(_) => Some(FullType::Scalar(CType::Long)),
        Exp::UIntConstant(_) => Some(FullType::Scalar(CType::UInt)),
        Exp::ULongConstant(_) => Some(FullType::Scalar(CType::ULong)),
        Exp::Int128Constant(_) => Some(FullType::Scalar(CType::Int128)),
        Exp::UInt128Constant(_) => Some(FullType::Scalar(CType::UInt128)),
        Exp::DoubleConstant(_) => Some(FullType::Scalar(CType::Double)),
        Exp::LongDoubleConstant(_) => Some(FullType::Scalar(CType::LongDouble)),
        Exp::StringLiteral(s) => Some(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::Char)),
            size: c_string_byte_len(s) + 1,
        }),
        Exp::Cast(ctype, Some(ft), _) => {
            if *ctype == CType::Pointer {
                Some(ft.clone())
            } else {
                Some(FullType::Scalar(*ctype))
            }
        }
        Exp::Cast(ctype, None, _) => Some(FullType::Scalar(*ctype)),
        Exp::Unary(UnaryOp::AddrOf, inner) => Some(FullType::Pointer(Box::new(
            expression_full_type_with_context(inner, var_full_types, struct_members)?,
        ))),
        Exp::Unary(UnaryOp::Deref, inner) => {
            match expression_full_type_with_context(inner, var_full_types, struct_members)? {
                FullType::Pointer(pointee) => Some(*pointee),
                _ => None,
            }
        }
        Exp::Subscript(arr, _) => {
            match expression_full_type_with_context(arr, var_full_types, struct_members)? {
                FullType::Array { elem, .. } => Some(*elem),
                FullType::Pointer(pointee) => Some(*pointee),
                _ => None,
            }
        }
        Exp::Dot(inner, member) => {
            let tag =
                match expression_full_type_with_context(inner, var_full_types, struct_members)? {
                    FullType::Struct(tag) => tag,
                    _ => return None,
                };
            struct_members
                .get(&tag)?
                .iter()
                .find(|m| m.name == *member)
                .map(|m| m.member_full_type.clone())
        }
        Exp::Arrow(inner, member) => {
            let tag =
                match expression_full_type_with_context(inner, var_full_types, struct_members)? {
                    FullType::Pointer(pointee) => match *pointee {
                        FullType::Struct(tag) => tag,
                        _ => return None,
                    },
                    _ => return None,
                };
            struct_members
                .get(&tag)?
                .iter()
                .find(|m| m.name == *member)
                .map(|m| m.member_full_type.clone())
        }
        _ => None,
    }
}

fn eval_integer_constant_value_with_type_context(
    exp: &Exp,
    var_full_types: &HashMap<String, FullType>,
    struct_members: &HashMap<String, Vec<MemberDeclaration>>,
    struct_defs: &IndexMap<String, StructDef>,
) -> Option<IntegerConstantValue> {
    match exp {
        Exp::SizeOf(inner) => {
            let full_type =
                expression_full_type_with_context(inner, var_full_types, struct_members)?;
            if full_type.contains_vla_placeholder_with(struct_defs) {
                return None;
            }
            Some(IntegerConstantValue::new(
                i128::try_from(full_type.checked_byte_size_with(struct_defs)?).ok()?,
                CType::ULong,
            ))
        }
        Exp::SizeOfType(_, ft) if !ft.contains_vla_placeholder_with(struct_defs) => {
            Some(IntegerConstantValue::new(
                i128::try_from(ft.checked_byte_size_with(struct_defs)?).ok()?,
                CType::ULong,
            ))
        }
        Exp::SizeOfType(_, _) => None,
        Exp::AlignOfType(ft) => Some(IntegerConstantValue::new(
            ft.alignment_with(struct_defs) as i128,
            CType::ULong,
        )),
        Exp::Cast(target, ft, inner) => {
            let value = eval_integer_constant_value_with_type_context(
                inner,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(inner))?;
            Some(cast_integer_constant(
                value,
                ft.as_ref().map_or(*target, FullType::to_ctype),
            ))
        }
        Exp::Unary(op, inner) => {
            let inner = eval_integer_constant_value_with_type_context(
                inner,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(inner))?;
            eval_integer_constant_value(&Exp::Unary(
                op.clone(),
                Box::new(integer_constant_exp_from_value(inner)?),
            ))
        }
        Exp::Binary(op, left, right) => {
            let left = eval_integer_constant_value_with_type_context(
                left,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(left))?;
            if (matches!(op, BinaryOp::LogicalAnd) && left.value == 0)
                || (matches!(op, BinaryOp::LogicalOr) && left.value != 0)
            {
                return Some(IntegerConstantValue::new(
                    (left.value != 0) as i128,
                    CType::Int,
                ));
            }
            let right = eval_integer_constant_value_with_type_context(
                right,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(right))?;
            eval_integer_constant_value(&Exp::Binary(
                op.clone(),
                Box::new(integer_constant_exp_from_value(left)?),
                Box::new(integer_constant_exp_from_value(right)?),
            ))
        }
        Exp::Conditional(cond, then_exp, else_exp) => {
            let cond = eval_integer_constant_value_with_type_context(
                cond,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(cond))?;
            let selected = if cond.value != 0 { then_exp } else { else_exp };
            let value = eval_integer_constant_value_with_type_context(
                selected,
                var_full_types,
                struct_members,
                struct_defs,
            )
            .or_else(|| eval_integer_constant_value(selected))?;
            Some(match integer_constant_expression_type(exp) {
                Some(ctype) if !ctype.is_floating() && !ctype.is_pointer() => {
                    cast_integer_constant(value, ctype)
                }
                _ => value,
            })
        }
        _ => eval_integer_constant_value(exp),
    }
}

fn integer_constant_exp_from_value(value: IntegerConstantValue) -> Option<Exp> {
    Some(match value.ctype {
        CType::Int => Exp::Constant(i64::try_from(value.value).ok()?),
        CType::Long => Exp::LongConstant(i64::try_from(value.value).ok()?),
        // Unsigned constants carry their bit pattern (values of 2^63 and up
        // are negative as i64 and read back with `as u64`).
        CType::UInt => Exp::UIntConstant(u64::try_from(value.value).ok()? as i64),
        CType::ULong => Exp::ULongConstant(u64::try_from(value.value).ok()? as i64),
        CType::Int128 => Exp::Int128Constant(value.value),
        CType::UInt128 => Exp::UInt128Constant(value.value as u128),
        _ => Exp::Constant(i64::try_from(value.value).ok()?),
    })
}

fn eval_integer_constant_value(exp: &Exp) -> Option<IntegerConstantValue> {
    match exp {
        Exp::Constant(c) => Some(IntegerConstantValue::new(*c as i128, CType::Int)),
        Exp::LongConstant(c) => Some(IntegerConstantValue::new(*c as i128, CType::Long)),
        Exp::UIntConstant(c) => Some(IntegerConstantValue::new(*c as u64 as i128, CType::UInt)),
        Exp::ULongConstant(c) => Some(IntegerConstantValue::new(*c as u64 as i128, CType::ULong)),
        Exp::Int128Constant(c) => Some(IntegerConstantValue::new(*c, CType::Int128)),
        Exp::UInt128Constant(c) => Some(IntegerConstantValue::new(*c as i128, CType::UInt128)),
        Exp::DoubleConstant(d) | Exp::LongDoubleConstant(d) => {
            Some(IntegerConstantValue::new(*d as i128, CType::Long))
        }
        Exp::SizeOfType(_, ft) if !ft.contains_vla_placeholder() => Some(
            IntegerConstantValue::new(constant_type_size(ft)? as i128, CType::ULong),
        ),
        Exp::SizeOfType(_, _) => None,
        Exp::AlignOfType(ft) => Some(IntegerConstantValue::new(
            constant_type_alignment(ft)? as i128,
            CType::ULong,
        )),
        Exp::Cast(target, _, inner) => {
            let value = eval_integer_constant_value(inner)?;
            Some(cast_integer_constant(value, *target))
        }
        Exp::Unary(op, inner) => {
            let value = eval_integer_constant_value(inner)?;
            match op {
                UnaryOp::Negate => Some(IntegerConstantValue::new(
                    value.value.wrapping_neg(),
                    value.ctype,
                )),
                UnaryOp::Complement => Some(cast_integer_constant(
                    IntegerConstantValue::new(!value.value, value.ctype),
                    value.ctype.promote(),
                )),
                UnaryOp::LogicalNot => Some(IntegerConstantValue::new(
                    (value.value == 0) as i128,
                    CType::Int,
                )),
                _ => None,
            }
        }
        Exp::Binary(op, left, right) => {
            let left = eval_integer_constant_value(left)?;
            if (matches!(op, BinaryOp::LogicalAnd) && left.value == 0)
                || (matches!(op, BinaryOp::LogicalOr) && left.value != 0)
            {
                return Some(IntegerConstantValue::new(
                    (left.value != 0) as i128,
                    CType::Int,
                ));
            }
            let right = eval_integer_constant_value(right)?;
            let operand_type = binary_constant_operand_type(op, left.ctype, right.ctype);
            if !operand_type.is_signed() {
                let left_u = unsigned_integer_constant_value(left, operand_type);
                let right_u = unsigned_integer_constant_value(right, operand_type);
                let value = match op {
                    BinaryOp::Add => left_u.wrapping_add(right_u),
                    BinaryOp::Sub => left_u.wrapping_sub(right_u),
                    BinaryOp::Mul => left_u.wrapping_mul(right_u),
                    BinaryOp::Div => {
                        if right_u == 0 {
                            return None;
                        }
                        left_u / right_u
                    }
                    BinaryOp::Mod => {
                        if right_u == 0 {
                            return None;
                        }
                        left_u % right_u
                    }
                    BinaryOp::BitwiseAnd => left_u & right_u,
                    BinaryOp::BitwiseNand => !(left_u & right_u),
                    BinaryOp::BitwiseOr => left_u | right_u,
                    BinaryOp::BitwiseXor => left_u ^ right_u,
                    BinaryOp::ShiftLeft => {
                        let amount = u32::try_from(right.value).ok()?;
                        left_u.checked_shl(amount)?
                    }
                    BinaryOp::ShiftRight => {
                        let amount = u32::try_from(right.value).ok()?;
                        left_u.checked_shr(amount)?
                    }
                    BinaryOp::LogicalAnd => (left_u != 0 && right_u != 0) as u128,
                    BinaryOp::LogicalOr => (left_u != 0 || right_u != 0) as u128,
                    BinaryOp::Equal => (left_u == right_u) as u128,
                    BinaryOp::NotEqual => (left_u != right_u) as u128,
                    BinaryOp::LessThan => (left_u < right_u) as u128,
                    BinaryOp::GreaterThan => (left_u > right_u) as u128,
                    BinaryOp::LessEqual => (left_u <= right_u) as u128,
                    BinaryOp::GreaterEqual => (left_u >= right_u) as u128,
                };
                let result_type = binary_constant_result_type(op, operand_type);
                return Some(IntegerConstantValue::new(
                    integer_constant_from_unsigned(value, operand_type),
                    result_type,
                ));
            }
            let left = left.value;
            let right = right.value;
            let value = match op {
                BinaryOp::Add => left.wrapping_add(right),
                BinaryOp::Sub => left.wrapping_sub(right),
                BinaryOp::Mul => left.wrapping_mul(right),
                BinaryOp::Div => {
                    if right == 0 {
                        return None;
                    }
                    left.checked_div(right)?
                }
                BinaryOp::Mod => {
                    if right == 0 {
                        return None;
                    }
                    left.checked_rem(right)?
                }
                BinaryOp::BitwiseAnd => left & right,
                BinaryOp::BitwiseNand => !(left & right),
                BinaryOp::BitwiseOr => left | right,
                BinaryOp::BitwiseXor => left ^ right,
                BinaryOp::ShiftLeft => {
                    let amount = u32::try_from(right).ok()?;
                    left.checked_shl(amount)?
                }
                BinaryOp::ShiftRight => {
                    let amount = u32::try_from(right).ok()?;
                    left.checked_shr(amount)?
                }
                BinaryOp::LogicalAnd => (left != 0 && right != 0) as i128,
                BinaryOp::LogicalOr => (left != 0 || right != 0) as i128,
                BinaryOp::Equal => (left == right) as i128,
                BinaryOp::NotEqual => (left != right) as i128,
                BinaryOp::LessThan => (left < right) as i128,
                BinaryOp::GreaterThan => (left > right) as i128,
                BinaryOp::LessEqual => (left <= right) as i128,
                BinaryOp::GreaterEqual => (left >= right) as i128,
            };
            let result_type = binary_constant_result_type(op, operand_type);
            Some(cast_integer_constant(
                IntegerConstantValue::new(value, operand_type),
                result_type,
            ))
        }
        Exp::Conditional(cond, then_exp, else_exp) => {
            let selected = if eval_integer_constant_value(cond)?.value != 0 {
                then_exp
            } else {
                else_exp
            };
            let value = eval_integer_constant_value(selected)?;
            Some(match integer_constant_expression_type(exp) {
                Some(ctype) if !ctype.is_floating() && !ctype.is_pointer() => {
                    cast_integer_constant(value, ctype)
                }
                _ => value,
            })
        }
        _ => None,
    }
}

pub fn resolve(program: Program) -> ResolveResult<ResolveOutput> {
    let mut resolver = Resolver::new();

    for decl in &program.declarations {
        match decl {
            Declaration::FunDecl(fd) => {
                let signature = FunctionSignature::from_decl(fd);
                if let Some(existing) = resolver.functions.get(&fd.name) {
                    if !existing.compatible_with(&signature, &resolver.transparent_unions) {
                        return Err(Diagnostic::resolve(
                            DiagnosticKind::ConflictingFunctionParameterCount {
                                name: fd.name.clone(),
                            },
                        ));
                    }
                }
                let mut signature = signature;
                signature.noreturn = signature.noreturn
                    || resolver
                        .functions
                        .get(&fd.name)
                        .is_some_and(|existing| existing.noreturn);
                resolver.functions.insert(fd.name.clone(), signature);
            }
            Declaration::VarDecl(vd) => {
                resolver.declare_global_var(&vd.name)?;
            }
            Declaration::StructDecl(sd) => {
                let unique_tag = resolver.declare_tag(&sd.tag)?;
                if sd.is_union && sd.transparent_union {
                    resolver.record_transparent_union(sd.tag.clone(), &sd.members);
                    resolver.record_transparent_union(unique_tag, &sd.members);
                }
            }
            Declaration::TypedefDecl => {}
        }
    }

    let mut declarations = program
        .declarations
        .into_iter()
        .map(|decl| {
            Ok(match decl {
                Declaration::FunDecl(fd) => Declaration::FunDecl(resolver.resolve_function(fd)?),
                Declaration::VarDecl(vd) => {
                    let init = vd.init.map(|e| resolver.resolve_exp(e)).transpose()?;
                    let dynamic_size = vd
                        .dynamic_size
                        .map(|e| resolver.resolve_exp(*e).map(Box::new))
                        .transpose()?;
                    let resolved_dft = vd
                        .decl_full_type
                        .map(|ft| resolver.resolve_struct_tags_in_ft(ft));
                    if let Some(ft) = resolved_dft.clone() {
                        resolver.record_var_full_type(&vd.name, ft);
                    }
                    Declaration::VarDecl(VarDeclaration {
                        name: vd.name,
                        var_type: vd.var_type,
                        ptr_info: vd.ptr_info,
                        array_dims: vd.array_dims,
                        decl_full_type: resolved_dft,
                        dynamic_size,
                        init,
                        storage_class: vd.storage_class,
                        alignment: vd.alignment,
                        alias: vd.alias,
                        cleanup: None,
                    })
                }
                Declaration::StructDecl(sd) => {
                    let unique_tag = resolver.resolve_tag(&sd.tag);
                    let resolved_members: Vec<MemberDeclaration> = sd
                        .members
                        .into_iter()
                        .map(|m| {
                            let resolved_ft =
                                resolver.resolve_struct_tags_in_ft(m.member_full_type);
                            MemberDeclaration {
                                name: m.name,
                                member_type: m.member_type,
                                member_full_type: resolved_ft,
                                bit_width: m.bit_width,
                                flexible_array: m.flexible_array,
                                alignment: m.alignment,
                                packed: m.packed,
                            }
                        })
                        .collect();
                    resolver.record_struct_members(unique_tag.clone(), resolved_members.clone());
                    let resolved_decl = StructDeclaration {
                        tag: unique_tag,
                        members: resolved_members,
                        is_union: sd.is_union,
                        transparent_union: sd.transparent_union,
                        packed: sd.packed,
                        alignment: sd.alignment,
                        reverse_storage_order: sd.reverse_storage_order,
                    };
                    resolver.record_struct_def(&resolved_decl)?;
                    Declaration::StructDecl(resolved_decl)
                }
                Declaration::TypedefDecl => Declaration::TypedefDecl,
            })
        })
        .collect::<ResolveResult<Vec<_>>>()?;
    declarations.extend(resolver.implicit_function_declarations());

    Ok(ResolveOutput {
        program: Program { declarations },
        warnings: resolver.warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lex, parse};

    fn warnings_for(source: &str) -> Result<Vec<Warning>, String> {
        let tokens = lex::lex(source)?;
        let ast = parse::parse(tokens)?;
        Ok(resolve(ast).map_err(|err| err.render())?.warnings)
    }

    fn require_err<T>(result: ResolveResult<T>, context: &str) -> ResolveResult<Diagnostic> {
        match result {
            Ok(_) => Err(Diagnostic::resolve(DiagnosticKind::ResolveError {
                message: format!("{context} unexpectedly succeeded"),
            })),
            Err(err) => Ok(err),
        }
    }

    #[test]
    fn integer_constant_eval_preserves_unsigned_cast_wrap() -> Result<(), String> {
        let exp = Exp::Binary(
            BinaryOp::Sub,
            Box::new(Exp::Cast(CType::UInt, None, Box::new(Exp::UIntConstant(0)))),
            Box::new(Exp::UIntConstant(1)),
        );

        assert_eq!(eval_integer_constant_exp(&exp), Some(4_294_967_295));
        Ok(())
    }

    #[test]
    fn integer_constant_eval_uses_wrapping_arithmetic_without_panicking() -> Result<(), String> {
        let exp = Exp::Binary(
            BinaryOp::Add,
            Box::new(Exp::LongConstant(i64::MAX)),
            Box::new(Exp::LongConstant(1)),
        );

        assert_eq!(eval_integer_constant_exp(&exp), Some(i64::MIN));
        Ok(())
    }

    #[test]
    fn integer_constant_eval_accepts_sizeof_type_values() -> Result<(), String> {
        assert_eq!(
            eval_integer_constant_exp(&Exp::SizeOfType(CType::Int, FullType::Scalar(CType::Int))),
            Some(4)
        );
        assert_eq!(
            eval_integer_constant_exp(&Exp::AlignOfType(FullType::Scalar(CType::Long))),
            Some(8)
        );
        Ok(())
    }

    #[test]
    fn integer_constant_eval_short_circuits_logical_operators() -> Result<(), String> {
        let divide_by_zero = Exp::Binary(
            BinaryOp::Div,
            Box::new(Exp::LongConstant(1)),
            Box::new(Exp::LongConstant(0)),
        );

        assert_eq!(
            eval_integer_constant_exp(&Exp::Binary(
                BinaryOp::LogicalAnd,
                Box::new(Exp::LongConstant(0)),
                Box::new(divide_by_zero.clone()),
            )),
            Some(0)
        );
        assert_eq!(
            eval_integer_constant_exp(&Exp::Binary(
                BinaryOp::LogicalOr,
                Box::new(Exp::LongConstant(1)),
                Box::new(divide_by_zero),
            )),
            Some(1)
        );
        Ok(())
    }

    #[test]
    fn constant_type_size_rejects_overflow() {
        let oversized = FullType::Array {
            elem: Box::new(FullType::Scalar(CType::Long)),
            size: usize::MAX,
        };
        assert_eq!(constant_type_size(&oversized), None);
        assert!(eval_integer_constant_value_with_type_context(
            &Exp::SizeOfType(CType::ULong, oversized),
            &HashMap::new(),
            &HashMap::new(),
            &IndexMap::new(),
        )
        .is_none());

        let vla = FullType::Array {
            elem: Box::new(FullType::Scalar(CType::Int)),
            size: VLA_STATIC_SCALE_FALLBACK,
        };
        assert!(eval_integer_constant_value(&Exp::SizeOfType(CType::ULong, vla)).is_none());
        let pointer_to_vla = FullType::Pointer(Box::new(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::Int)),
            size: VLA_STATIC_SCALE_FALLBACK,
        }));
        assert!(!pointer_to_vla.contains_vla_placeholder());
        assert_eq!(
            eval_integer_constant_value(&Exp::SizeOfType(CType::ULong, pointer_to_vla))
                .map(|value| value.value),
            Some(8)
        );
    }

    #[test]
    fn warns_on_unreachable_statement_after_return_in_block() -> Result<(), String> {
        let warnings = warnings_for("int main(void) { return 0; 1 + 2; }\n")?;

        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0].kind,
            WarningKind::UnreachableStatement {
                after: "return".to_string()
            }
        );
        assert_eq!(
            warnings[0].render(),
            "resolve warning: unreachable statement after return"
        );
        Ok(())
    }

    #[test]
    fn warns_on_unreachable_statement_after_loop_control_in_block() -> Result<(), String> {
        let warnings = warnings_for(
            "int main(void) { while (1) { break; 1 + 2; continue; 3 + 4; } return 0; }\n",
        )?;

        assert_eq!(warnings.len(), 2);
        assert_eq!(
            warnings[0].kind,
            WarningKind::UnreachableStatement {
                after: "break".to_string()
            }
        );
        assert_eq!(
            warnings[1].kind,
            WarningKind::UnreachableStatement {
                after: "continue".to_string()
            }
        );
        Ok(())
    }

    #[test]
    fn does_not_warn_on_label_entry_after_return() -> Result<(), String> {
        let warnings = warnings_for("int main(void) { goto again; return 0; again: return 1; }\n")?;

        assert!(warnings.is_empty());
        Ok(())
    }

    #[test]
    fn resolve_returns_warnings_with_program() -> Result<(), String> {
        let tokens = lex::lex("int main(void) { return 0; 1 + 2; }\n")?;
        let ast = parse::parse(tokens)?;

        let output = resolve(ast).map_err(|err| err.render())?;
        assert_eq!(output.warnings.len(), 1);
        Ok(())
    }

    #[test]
    fn empty_scope_stack_reports_structured_resolve_error() -> ResolveResult<()> {
        let mut resolver = Resolver::new();
        resolver.scopes.clear();

        let err = require_err(
            resolver.declare_var("x"),
            "missing scope should be an error",
        )?;

        assert_eq!(
            err.kind,
            DiagnosticKind::ResolveError {
                message: "resolver scope stack is empty".to_string()
            }
        );
        Ok(())
    }

    #[test]
    fn empty_tag_scope_stack_reports_structured_resolve_error() -> ResolveResult<()> {
        let mut resolver = Resolver::new();
        resolver.tag_scopes.clear();

        let err = require_err(
            resolver.declare_tag("S"),
            "missing tag scope should be an error",
        )?;

        assert_eq!(
            err.kind,
            DiagnosticKind::ResolveError {
                message: "resolver tag scope stack is empty".to_string()
            }
        );
        Ok(())
    }

    #[test]
    fn warns_on_missing_return_in_non_void_function() -> Result<(), String> {
        let warnings = warnings_for("int f(int x) { if (x) { return 1; } }\n")?;

        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0].kind,
            WarningKind::MissingReturn {
                function: "f".to_string()
            }
        );
        Ok(())
    }

    #[test]
    fn infinite_loops_and_exhaustive_switches_satisfy_missing_return_analysis() -> Result<(), String>
    {
        let warnings = warnings_for(
            "int a(int x) { for (;;) { if (x) return 1; x++; } }\n\
             int b(int x) { while (1) { if (x) return 1; x++; } }\n\
             int c(int x) { switch (x) { case 1: return 1; default: return 2; } }\n",
        )?;
        assert!(warnings.is_empty(), "{warnings:?}");

        let warnings = warnings_for(
            "int a(int x) { for (;;) { if (x) break; x++; } }\n\
             int b(int x) { switch (x) { case 1: return 1; } }\n\
             int c(int x) { switch (x) { case 1: break; default: return 2; } }\n",
        )?;
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        Ok(())
    }

    #[test]
    fn unreachable_case_break_does_not_make_switch_fall_through() -> Result<(), String> {
        let warnings = warnings_for(
            "int f(int x) { switch(x) { case 1: return 1; break; default: return 2; break; } }",
        )?;
        assert!(warnings.is_empty(), "{warnings:?}");

        let warnings = warnings_for(
            "int f(int x) { switch(x) { default: return 1; case 1: x++; } }\n\
             int g(int x) { switch(x) { case 1: if (x) return 1; break; default: return 2; } }",
        )?;
        assert_eq!(
            warnings
                .iter()
                .filter(|w| matches!(w.kind, WarningKind::MissingReturn { .. }))
                .count(),
            2,
            "{warnings:?}"
        );
        Ok(())
    }

    #[test]
    fn defensive_fallback_return_does_not_warn() -> Result<(), String> {
        let warnings = warnings_for("int f(void) { return 0; return -1; }")?;
        assert!(warnings.is_empty(), "{warnings:?}");
        Ok(())
    }

    #[test]
    fn null_statements_after_return_do_not_hide_later_unreachable_code() -> Result<(), String> {
        let warnings = warnings_for("int f(void) { return 1;; } int g(void) { return 1;;; 2; }")?;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(matches!(
            warnings[0].kind,
            WarningKind::UnreachableStatement { .. }
        ));
        Ok(())
    }

    #[test]
    fn does_not_warn_when_main_falls_off_end() -> Result<(), String> {
        let warnings = warnings_for("int main(void) { int x = 1; x = x + 1; }\n")?;

        assert!(warnings.is_empty(), "{warnings:?}");
        Ok(())
    }

    #[test]
    fn noreturn_direct_call_satisfies_missing_return_analysis() -> Result<(), String> {
        let warnings = warnings_for(
            "_Noreturn void die(void); int f(int x) { if (x) { return 1; } die(); }\n",
        )?;

        assert!(warnings.is_empty(), "{warnings:?}");
        Ok(())
    }

    #[test]
    fn warns_on_unreachable_statement_after_noreturn_direct_call() -> Result<(), String> {
        let warnings =
            warnings_for("_Noreturn void die(void); int f(void) { die(); return 1; }\n")?;

        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0].kind,
            WarningKind::UnreachableStatement {
                after: "noreturn call".to_string()
            }
        );
        Ok(())
    }
}
