//! Locals that need more alignment than the stack has.
//!
//! The stack pointer is only a multiple of 16. A local with a larger alignment
//! lives in a buffer with room to spare, and is reached through a pointer to
//! the first aligned byte that is computed on entry to the function.

use super::*;

/// What a call guarantees for the stack pointer.
const STACK_ALIGNMENT: usize = 16;

pub(super) struct AlignedLocal {
    name: String,
    ft: FullType,
    alignment: usize,
}

impl AlignedLocal {
    fn pointer(&self) -> String {
        format!("{}.aligned", self.name)
    }
}

impl TackyGen {
    /// Rewrites `body` to reach its over-aligned locals through pointers.
    pub(super) fn replace_aligned_locals(&mut self, body: Block) -> (Block, Vec<AlignedLocal>) {
        let mut locals = Vec::new();
        self.find_aligned_locals(&body, &mut locals);
        if locals.is_empty() {
            return (body, locals);
        }
        let mut used = Vec::new();
        Self::collect_used_vars_block(&body, &mut used);
        // A register is better for a value whose address nobody can see.
        locals.retain(|local| {
            local.ft.is_array()
                || local.ft.is_struct()
                || used.contains(&format!("&{}", local.name))
        });
        let pointers: HashMap<String, String> = locals
            .iter()
            .map(|local| (local.name.clone(), local.pointer()))
            .collect();
        if pointers.is_empty() {
            return (body, locals);
        }
        let body = self.move_initializers(body, &pointers);
        (Self::rewrite_capture_block(body, &pointers), locals)
    }

    /// Reserves the buffers and computes the pointers.
    pub(super) fn emit_aligned_locals(&mut self, locals: Vec<AlignedLocal>) -> TackyResult<()> {
        for local in locals {
            let size = local
                .ft
                .checked_byte_size_with(&self.struct_defs)
                .and_then(|size| size.checked_add(local.alignment - STACK_ALIGNMENT))
                .ok_or_else(|| "aligned object is too large".to_string())?;
            let buffer = format!("{}.buffer", local.name);
            self.register_var(
                &buffer,
                FullType::Array {
                    elem: Box::new(FullType::Scalar(CType::Char)),
                    size,
                },
            );
            self.array_sizes.insert(buffer.clone(), size);
            self.symbol_alignments
                .insert(buffer.clone(), STACK_ALIGNMENT);
            let address = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(buffer),
                dst: address.clone(),
            });
            let aligned = self.emit_aligned_pointer(address, local.alignment);
            let pointer = local.pointer();
            self.register_var(&pointer, FullType::Pointer(Box::new(local.ft)));
            self.emit(TackyInstr::Copy {
                src: aligned,
                dst: TackyVal::Var(pointer),
            });
        }
        Ok(())
    }

    fn aligned_local(&self, vd: &VarDeclaration) -> Option<AlignedLocal> {
        let ft = vd.decl_full_type.as_ref()?;
        let declared = vd.alignment.map_or(1, |alignment| alignment.get());
        let alignment = declared.max(ft.alignment_with(&self.struct_defs));
        (alignment > STACK_ALIGNMENT
            && vd.storage_class.is_none()
            && vd.cleanup.is_none()
            && !ft.contains_vla_placeholder_with(&self.struct_defs))
        .then(|| AlignedLocal {
            name: vd.name.clone(),
            ft: ft.clone(),
            alignment,
        })
    }

    fn find_aligned_locals(&mut self, block: &Block, found: &mut Vec<AlignedLocal>) {
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    found.extend(self.aligned_local(vd))
                }
                // The names are unique, so the type may be known early.
                BlockItem::Declaration(Declaration::StructDecl(sd)) => {
                    if let Ok(def) = StructDef::from_declaration(sd, &self.struct_defs) {
                        self.struct_defs.insert(sd.tag.clone(), def);
                    }
                }
                BlockItem::Statement(stmt) => self.find_aligned_locals_stmt(stmt, found),
                _ => {}
            }
        }
    }

    fn find_aligned_locals_stmt(&mut self, stmt: &Statement, found: &mut Vec<AlignedLocal>) {
        match stmt {
            Statement::Block(block) => self.find_aligned_locals(block, found),
            Statement::If(_, then_stmt, else_stmt) => {
                self.find_aligned_locals_stmt(then_stmt, found);
                if let Some(else_stmt) = else_stmt {
                    self.find_aligned_locals_stmt(else_stmt, found);
                }
            }
            Statement::For { init, body, .. } => {
                if let ForInit::Declaration(vd) = init.as_ref() {
                    found.extend(self.aligned_local(vd));
                }
                self.find_aligned_locals_stmt(body, found);
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::Label(_, body)
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => self.find_aligned_locals_stmt(body, found),
            _ => {}
        }
    }

    /// Replaces the declarations of `pointers` with assignments.
    fn move_initializers(&self, block: Block, pointers: &HashMap<String, String>) -> Block {
        let mut result = Vec::with_capacity(block.len());
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(vd))
                    if pointers.contains_key(&vd.name) =>
                {
                    result.extend(self.initialize_aligned_local(vd))
                }
                BlockItem::Statement(stmt) => result.push(BlockItem::Statement(
                    self.move_initializers_stmt(stmt, pointers),
                )),
                item => result.push(item),
            }
        }
        result
    }

    fn initialize_aligned_local(&self, mut vd: VarDeclaration) -> Vec<BlockItem> {
        let Some(init) = vd.init.take() else {
            return Vec::new();
        };
        let target = Exp::Var(vd.name.clone());
        let expression = |exp| BlockItem::Statement(Statement::Expression(exp));
        let Some(ft) = vd.decl_full_type.clone() else {
            return Vec::new();
        };
        let listed = matches!(init, Exp::ArrayInit(_)) || ft.is_array();
        if !listed {
            return vec![expression(Exp::Assign(Box::new(target), Box::new(init)))];
        }
        // Lists and strings only initialize whole objects.
        let source = format!("{}.initial", vd.name);
        vd.name.clone_from(&source);
        vd.alignment = None;
        vd.init = Some(init);
        let source = Exp::Var(source);
        let copy = if ft.is_array() {
            let size = ft.byte_size_with(&self.struct_defs) as i64;
            Exp::FunctionCall(
                "__builtin_memcpy".to_string(),
                vec![target, source, Exp::ULongConstant(size)],
            )
        } else {
            Exp::Assign(Box::new(target), Box::new(source))
        };
        vec![
            BlockItem::Declaration(Declaration::VarDecl(vd)),
            expression(copy),
        ]
    }

    fn move_initializers_stmt(
        &self,
        stmt: Statement,
        pointers: &HashMap<String, String>,
    ) -> Statement {
        let nested = |stmt: Box<Statement>| Box::new(self.move_initializers_stmt(*stmt, pointers));
        match stmt {
            Statement::Block(block) => Statement::Block(self.move_initializers(block, pointers)),
            Statement::If(condition, then_stmt, else_stmt) => {
                Statement::If(condition, nested(then_stmt), else_stmt.map(nested))
            }
            Statement::While {
                condition,
                body,
                label,
            } => Statement::While {
                condition,
                body: nested(body),
                label,
            },
            Statement::DoWhile {
                body,
                condition,
                label,
            } => Statement::DoWhile {
                body: nested(body),
                condition,
                label,
            },
            Statement::For {
                init,
                condition,
                post,
                body,
                label,
            } => {
                let mut before = Vec::new();
                let init = match *init {
                    ForInit::Declaration(vd) if pointers.contains_key(&vd.name) => {
                        before = self.initialize_aligned_local(vd);
                        ForInit::Expression(None)
                    }
                    init => init,
                };
                let stmt = Statement::For {
                    init: Box::new(init),
                    condition,
                    post,
                    body: nested(body),
                    label,
                };
                if before.is_empty() {
                    return stmt;
                }
                before.push(BlockItem::Statement(stmt));
                Statement::Block(before)
            }
            Statement::Label(name, body) => Statement::Label(name, nested(body)),
            Statement::Switch {
                control,
                body,
                label,
                cases,
            } => Statement::Switch {
                control,
                body: nested(body),
                label,
                cases,
            },
            Statement::Case {
                value,
                end_value,
                body,
                label,
            } => Statement::Case {
                value,
                end_value,
                body: nested(body),
                label,
            },
            Statement::Default { body, label } => Statement::Default {
                body: nested(body),
                label,
            },
            stmt => stmt,
        }
    }
}
