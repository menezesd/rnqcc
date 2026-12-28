//! Parser methods for initializers, statements, and expressions.
//! Continuation of `impl Parser` (see mod.rs).

use super::*;

impl Parser {
    fn consume_standalone_enum_attributes(&mut self) {
        let mut end = self.pos;
        while matches!(self.tokens.get(end), Some(Token::AttributeDeprecated(_))) {
            end += 1;
        }
        if matches!(self.tokens.get(end), Some(Token::Semicolon)) {
            self.pos = end;
        }
    }

    fn character_literal_exp(&self, token: &Token) -> Option<Exp> {
        match token {
            Token::CharLiteral(value) => Some(Exp::Constant(*value)),
            Token::HighByteCharLiteral(value) => {
                let unsigned =
                    self.target.arch == Arch::AArch64 && self.target.os == TargetOs::Linux;
                Some(Exp::Constant(if unsigned { *value } else { *value - 256 }))
            }
            Token::WideCharLiteral(value) => {
                if CType::wchar_for(self.target) == CType::UInt {
                    Some(Exp::UIntConstant(*value))
                } else {
                    Some(Exp::Constant(*value))
                }
            }
            Token::Utf8CharLiteral(value) => Some(Exp::Cast(
                CType::UChar,
                None,
                Box::new(Exp::Constant(*value)),
            )),
            Token::Utf16CharLiteral(value) => Some(Exp::Cast(
                CType::UShort,
                None,
                Box::new(Exp::Constant(*value)),
            )),
            Token::Utf32CharLiteral(value) => Some(Exp::UIntConstant(*value)),
            _ => None,
        }
    }

    pub(super) fn parse_array_init(&mut self) -> ParseResult<Exp> {
        self.expect_token(Token::OpenBrace)?;
        let mut elems = Vec::new();
        if !self.at(&Token::CloseBrace) {
            elems.push(self.parse_init_element()?);
            while self.eat(&Token::Comma) {
                if self.at(&Token::CloseBrace) {
                    break;
                } // trailing comma
                elems.push(self.parse_init_element()?);
            }
        }
        self.expect_token(Token::CloseBrace)?;
        Ok(Exp::ArrayInit(elems))
    }

    /// Parse one element of an initializer list.
    pub(super) fn parse_init_element(&mut self) -> ParseResult<Exp> {
        if matches!(self.peek(), Some(Token::Identifier(_)))
            && self.tokens.get(self.pos + 1) == Some(&Token::Colon)
        {
            let field = self.parse_identifier()?;
            self.expect_token(Token::Colon)?;
            let value = if self.at(&Token::OpenBrace) {
                self.parse_array_init()?
            } else {
                self.parse_assignment()?
            };
            return Ok(Exp::DesignatedInit(
                vec![Designator::Field(field)],
                Box::new(value),
            ));
        }
        let designators = self.parse_designators()?;
        let value = if self.at(&Token::OpenBrace) {
            self.parse_array_init()?
        } else {
            self.parse_assignment()?
        };
        if designators.is_empty() {
            Ok(value)
        } else {
            Ok(Exp::DesignatedInit(designators, Box::new(value)))
        }
    }

    /// Parse designator sequences like `.field =`, `[index] =`, or `.a.b[0] =`.
    pub(super) fn parse_designators(&mut self) -> ParseResult<Vec<Designator>> {
        let mut designators = Vec::new();
        loop {
            if self.eat(&Token::Dot) {
                designators.push(Designator::Field(self.parse_identifier()?));
            } else if self.eat(&Token::OpenBracket) {
                let index = self.parse_expression()?;
                if self.eat(&Token::Ellipsis) {
                    let end = self.parse_expression()?;
                    self.expect_token(Token::CloseBracket)?;
                    // Preserve the layout context for sizeof(member) in range bounds.
                    let fold_bound = |e| {
                        self.eval_integer_constant_exp_with_layout(&e)
                            .map(Exp::LongConstant)
                            .unwrap_or(e)
                    };
                    designators.push(Designator::IndexRange(
                        Box::new(fold_bound(index)),
                        Box::new(fold_bound(end)),
                    ));
                    continue;
                }
                self.expect_token(Token::CloseBracket)?;
                designators.push(Designator::Index(Box::new(index)));
            } else {
                break;
            }
        }
        if !designators.is_empty() {
            self.expect_token(Token::Assign)?;
        }
        Ok(designators)
    }

    pub(super) fn extract_array_dims(ft: &FullType) -> Option<Vec<usize>> {
        match ft {
            FullType::Array { elem, size } => {
                let mut dims = vec![*size];
                let mut inner = elem.as_ref();
                while let FullType::Array { elem: e, size: s } = inner {
                    dims.push(*s);
                    inner = e;
                }
                Some(dims)
            }
            _ => None,
        }
    }

    pub(super) fn is_type_keyword_at_pos(&self) -> bool {
        match self.peek() {
            Some(tok) => self.is_type_keyword(tok),
            None => false,
        }
    }

    /// Parse `struct tag` as a type specifier
    pub(super) fn replace_scalar_struct(ft: &FullType, tag: &str) -> FullType {
        match ft {
            FullType::Scalar(CType::Struct) => FullType::Struct(tag.to_string()),
            FullType::Pointer(inner) => {
                FullType::Pointer(Box::new(Self::replace_scalar_struct(inner, tag)))
            }
            FullType::Function {
                return_type,
                params,
                variadic,
                zero_fixed_variadic,
            } => FullType::Function {
                return_type: Box::new(Self::replace_scalar_struct(return_type, tag)),
                params: params
                    .iter()
                    .map(|p| Self::replace_scalar_struct(p, tag))
                    .collect(),
                variadic: *variadic,
                zero_fixed_variadic: *zero_fixed_variadic,
            },
            FullType::Array { elem, size } => FullType::Array {
                elem: Box::new(Self::replace_scalar_struct(elem, tag)),
                size: *size,
            },
            other => other.clone(),
        }
    }

    pub(super) fn validate_flexible_array_members(
        &self,
        members: &[MemberDeclaration],
        is_union: bool,
    ) -> ParseResult<()> {
        for (index, member) in members.iter().enumerate() {
            if !member.flexible_array {
                continue;
            }
            if is_union {
                return Err(self.format_error("flexible array member not allowed in union"));
            }
            if member.name.is_empty() {
                return Err(self.format_error("flexible array member must be named"));
            }
            if member.bit_width.is_some() {
                return Err(self.format_error("flexible array member cannot be a bit-field"));
            }
            if index + 1 != members.len() {
                return Err(self.format_error("flexible array member must be last"));
            }
            if members.len() == 1 {
                return Err(self.format_error("flexible array member requires a previous member"));
            }
        }
        Ok(())
    }

    pub(super) fn parse_struct_members(
        &mut self,
        owner: &str,
    ) -> ParseResult<Vec<MemberDeclaration>> {
        self.expect_token(Token::OpenBrace)?;
        let mut members = Vec::new();
        while !self.at(&Token::CloseBrace) {
            if self.peek().is_none() {
                return Err(self.format_error("expected CloseBrace but found end of input"));
            }
            if self.at(&Token::KWStaticAssert) {
                self.parse_static_assert_declaration()?;
                continue;
            }
            // GNU C allows empty declarations between members.
            if self.eat(&Token::Semicolon) {
                continue;
            }
            let member_attrs = self.consume_member_attributes()?;
            let spec_start = self.pos;
            let base_type = self.parse_type()?;
            let typedef_alignment = self.take_typedef_alignment();
            let type_attrs = self.consume_member_attributes()?;
            let member_attrs = Self::merge_member_attributes(member_attrs, type_attrs);
            let base_struct_tag = if base_type == CType::Struct {
                self.last_struct_tag.clone()
            } else {
                None
            };
            let base_typedef_full_type = self.last_typedef_full_type.clone();
            loop {
                self.last_typedef_full_type = base_typedef_full_type.clone();
                self.pending_flexible_array_bound = false;
                let (name, full_type, function) =
                    if base_type == CType::Struct && self.at(&Token::Semicolon) {
                        let Some(tag) = self.last_struct_tag.clone() else {
                            return Err(self.format_error("anonymous aggregate member has no type"));
                        };
                        (String::new(), FullType::Struct(tag), None)
                    } else if self.at(&Token::Colon) {
                        (String::new(), FullType::Scalar(base_type), None)
                    } else {
                        self.parse_declarator_full(base_type)?
                    };
                if function.is_some() {
                    return Err(
                        self.format_error("struct or union member cannot have function type")
                    );
                }
                let mask = self.qualifier_mask(&self.tokens[spec_start..self.pos]);
                if mask != 0 {
                    self.member_qualifiers
                        .entry(owner.to_owned())
                        .or_default()
                        .insert(name.clone(), mask);
                }
                let flexible_array = self.pending_flexible_array_bound;
                self.pending_flexible_array_bound = false;
                // Replace Scalar(Struct) with FullType::Struct(tag)
                let mut member_full_type = if base_type == CType::Struct {
                    if let Some(ref tag) = base_struct_tag {
                        Self::replace_scalar_struct(&full_type, tag)
                    } else {
                        full_type
                    }
                } else {
                    full_type
                };
                let bit_width = if self.eat(&Token::Colon) {
                    let width_exp = self.parse_assignment()?;
                    let width = self
                        .eval_integer_constant_exp_with_layout(&width_exp)
                        .ok_or_else(|| {
                            self.format_error("expected integer constant bit-field width")
                        })?;
                    if width < 0 {
                        return Err(self.format_error("bit-field width must be non-negative"));
                    }
                    let width = u8::try_from(width)
                        .map_err(|_| self.format_error("bit-field width is too large"))?;
                    Some(width)
                } else {
                    None
                };
                let post_attrs = self.consume_member_attributes()?;
                let member_attrs = Self::merge_member_attributes(member_attrs.clone(), post_attrs);
                member_full_type =
                    Self::apply_declarator_mode(member_full_type, member_attrs.mode.as_deref());
                let member_type = member_full_type.to_ctype();
                let type_alignment = typedef_alignment.filter(|_| {
                    Self::keeps_typedef_alignment(
                        &member_full_type,
                        base_typedef_full_type.as_ref(),
                    )
                });
                // An aligned array member affects the enclosing layout only.
                // The element type retains its original alignment and stride.
                members.push(MemberDeclaration {
                    name,
                    member_type,
                    member_full_type,
                    bit_width,
                    flexible_array,
                    alignment: member_attrs.alignment,
                    type_alignment,
                    packed: member_attrs.packed,
                });
                if self.eat(&Token::Comma) {
                    continue;
                }
                if self.at(&Token::CloseBrace) {
                    break;
                }
                self.expect_token(Token::Semicolon)?;
                break;
            }
            self.last_typedef_full_type = None;
        }
        self.expect_token(Token::CloseBrace)?;
        Ok(members)
    }

    pub(super) fn parse_struct_type_specifier(&mut self) -> ParseResult<(CType, String)> {
        let is_union = self.at(&Token::KWUnion);
        if is_union {
            self.advance()?;
        } else {
            self.expect_token(Token::KWStruct)?;
        }
        let prefix_attrs = self.consume_aggregate_attributes()?;
        // Tag is optional for anonymous structs/unions
        let tag = if let Some(Token::Identifier(_)) = self.peek() {
            self.parse_identifier()?
        } else {
            // Anonymous struct/union — generate a unique tag
            let tag = format!("__anon_{}", self.pos);
            tag
        };
        // If followed by { members }, parse the struct body and record a pending definition
        if self.at(&Token::OpenBrace) {
            let members = self.parse_struct_members(&tag)?;
            let suffix_attrs = self.consume_aggregate_attributes()?;
            self.validate_flexible_array_members(&members, is_union)?;
            let attrs = Self::merge_aggregate_attributes(prefix_attrs, suffix_attrs);
            let declaration = StructDeclaration {
                tag: tag.clone(),
                members,
                is_union,
                transparent_union: attrs.transparent_union,
                packed: attrs.packed,
                alignment: attrs.alignment,
                reverse_storage_order: attrs.reverse_storage_order,
            };
            self.record_struct_definition(&declaration)?;
            self.pending_struct_decls.push(declaration);
        }
        self.last_struct_tag = Some(tag.clone());
        Ok((CType::Struct, tag))
    }

    pub(super) fn parse_static_assert_declaration(&mut self) -> ParseResult<()> {
        self.expect_token(Token::KWStaticAssert)?;
        self.expect_token(Token::OpenParen)?;
        let condition = self.parse_assignment()?;
        let value = self
            .eval_integer_constant_exp_with_layout(&condition)
            .ok_or_else(|| self.format_error("static assertion condition must be constant"))?;
        if self.eat(&Token::Comma) {
            match self.peek() {
                Some(Token::StringLiteral(_) | Token::StringLiteralWithWideForm(_, _)) => {
                    // Adjacent literals concatenate: `#X " is too long"`.
                    while matches!(
                        self.peek(),
                        Some(Token::StringLiteral(_) | Token::StringLiteralWithWideForm(_, _))
                    ) {
                        self.advance()?;
                    }
                }
                _ => return Err(self.format_error("expected string literal in static assertion")),
            }
        }
        self.expect_token(Token::CloseParen)?;
        self.expect_token(Token::Semicolon)?;
        if value == 0 {
            return Err(self.format_error("static assertion failed"));
        }
        Ok(())
    }

    /// Declaration specifiers may come in any order. For
    /// `struct S { ... } typedef T;` (or `enum E {...} static x;`) move the
    /// storage-class keyword in front of the tag so the ordinary paths apply.
    pub(super) fn hoist_storage_class_after_tag_body(&mut self) {
        if !matches!(
            self.tokens.get(self.pos),
            Some(Token::KWStruct | Token::KWUnion | Token::KWEnum)
        ) {
            return;
        }
        // The tag body brace follows the keyword directly or after the tag;
        // anything else (`struct S f(void) { ... }`) is not a tag body.
        let open = match (self.tokens.get(self.pos + 1), self.tokens.get(self.pos + 2)) {
            (Some(Token::OpenBrace), _) => self.pos + 1,
            (Some(Token::Identifier(_)), Some(Token::OpenBrace)) => self.pos + 2,
            _ => return,
        };
        let mut depth = 0usize;
        let mut close = None;
        for (index, token) in self.tokens.iter().enumerate().skip(open) {
            match token {
                Token::OpenBrace => depth += 1,
                Token::CloseBrace => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            return;
        };
        if matches!(
            self.tokens.get(close + 1),
            Some(Token::KWTypedef | Token::KWStatic | Token::KWExtern)
        ) {
            self.tokens[self.pos..=close + 1].rotate_right(1);
        }
    }

    pub(super) fn parse_declaration(&mut self) -> ParseResult<Declaration> {
        self.pending_weakref = None;
        if self.eat(&Token::Semicolon) {
            return Ok(Declaration::TypedefDecl);
        }
        self.hoist_storage_class_after_tag_body();
        if self.at(&Token::KWStaticAssert) {
            self.parse_static_assert_declaration()?;
            return Ok(Declaration::TypedefDecl);
        }
        // Check for standalone enum declaration: enum Tag { ... };
        if self.at(&Token::KWEnum) {
            let save_pos = self.pos;
            self.advance()?; // consume 'enum'
                             // Optional tag
            if let Some(Token::Identifier(_)) = self.peek() {
                self.advance()?;
            }
            if self.at(&Token::OpenBrace) {
                self.pos = save_pos;
                // Parse through parse_specifiers which handles enum body
                let (_sc, _base_type) = self.parse_specifiers()?;
                self.last_typedef_full_type = None;
                if self.at(&Token::Semicolon) {
                    self.advance()?;
                    return Ok(Declaration::TypedefDecl); // no-op, constants already registered
                }
                // Not a standalone enum — has a variable name after. Put back and re-parse.
                self.pos = save_pos;
            } else {
                self.pos = save_pos;
            }
        }
        // Check for standalone struct/union declaration: struct/union tag { members };
        if self.at(&Token::KWStruct) || self.at(&Token::KWUnion) {
            let is_union = self.at(&Token::KWUnion);
            let save_pos = self.pos;
            self.advance()?; // consume 'struct' or 'union'
            let prefix_attrs = self.consume_aggregate_attributes()?;
            if let Some(Token::Identifier(_)) = self.peek() {
                let tag = self.parse_identifier()?;
                if self.at(&Token::OpenBrace) {
                    let members = self.parse_struct_members(&tag)?;
                    let suffix_attrs = self.consume_aggregate_attributes()?;
                    self.validate_flexible_array_members(&members, is_union)?;
                    if self.at(&Token::Semicolon) {
                        self.advance()?;
                        let attrs = Self::merge_aggregate_attributes(prefix_attrs, suffix_attrs);
                        let declaration = StructDeclaration {
                            tag: tag.clone(),
                            members,
                            is_union,
                            transparent_union: attrs.transparent_union,
                            packed: attrs.packed,
                            alignment: attrs.alignment,
                            reverse_storage_order: attrs.reverse_storage_order,
                        };
                        self.record_struct_definition(&declaration)?;
                        return Ok(Declaration::StructDecl(declaration));
                    }
                } else if self.at(&Token::Semicolon) {
                    self.advance()?;
                    return Ok(Declaration::StructDecl(StructDeclaration {
                        tag,
                        members: vec![],
                        is_union,
                        transparent_union: prefix_attrs.transparent_union,
                        packed: prefix_attrs.packed,
                        alignment: prefix_attrs.alignment,
                        reverse_storage_order: prefix_attrs.reverse_storage_order,
                    }));
                }
            }
            // Not a standalone decl — put back and let parse_specifiers handle it
            self.pos = save_pos;
        }
        if let Some(Token::Identifier(name)) = self.peek().cloned() {
            if !self.is_type_keyword(&Token::Identifier(name.clone()))
                && self.pos + 1 < self.tokens.len()
                && self.tokens[self.pos + 1] == Token::OpenParen
            {
                let name = self.parse_identifier()?;
                self.expect_token(Token::OpenParen)?;
                let (
                    params,
                    param_full_types,
                    deprecated_params,
                    variadic,
                    zero_fixed_variadic,
                    old_style,
                    param_vla_bounds,
                ) = self.parse_param_list()?;
                self.expect_token(Token::CloseParen)?;
                let func_info = FunctionDeclaratorInfo {
                    params,
                    param_full_types,
                    deprecated_params,
                    variadic,
                    zero_fixed_variadic,
                    old_style,
                    param_vla_bounds,
                };
                let func_info = if self.at(&Token::Semicolon) || self.at(&Token::OpenBrace) {
                    func_info
                } else {
                    self.parse_old_style_param_declarations(func_info)?
                };
                let return_ft = FullType::Scalar(CType::Int);
                self.add_value_type(
                    name.clone(),
                    Self::function_full_type(return_ft.clone(), &func_info),
                )?;
                let param_value_types =
                    Self::param_value_types(&func_info.params, &func_info.param_full_types);
                let volatile_params = self.volatile_params(&func_info.params);
                let body = if self.at(&Token::OpenBrace) {
                    Some(self.parse_function_body_preserving_type_decls(
                        &name,
                        &param_value_types,
                        &func_info.param_vla_bounds,
                    )?)
                } else {
                    self.expect_token(Token::Semicolon)?;
                    None
                };
                return Ok(Declaration::FunDecl(FunctionDeclaration {
                    name,
                    return_type: CType::Int,
                    return_ptr_info: None,
                    return_full_type: Some(return_ft),
                    params: func_info.params,
                    volatile_params,
                    body,
                    storage_class: None,
                    param_full_types: func_info.param_full_types,
                    deprecated_params: func_info.deprecated_params,
                    variadic: func_info.variadic,
                    zero_fixed_variadic: func_info.zero_fixed_variadic,
                    old_style: func_info.old_style,
                    noreturn: false,
                    no_instrument_function: false,
                    is_inline: false,
                    gnu_inline: false,
                }));
            }
        }
        let spec_start = self.pos;
        let (mut sc, base_type) = self.parse_specifiers()?;
        let qualifiers = self.qualifier_mask(&self.tokens[spec_start..self.pos]);
        let is_auto_type = std::mem::take(&mut self.pending_auto_type);
        let spec_noreturn = std::mem::take(&mut self.pending_noreturn);
        let spec_no_instrument = std::mem::take(&mut self.pending_no_instrument_function);
        sc = self.consume_post_type_storage_class(sc)?;
        let spec_inline = std::mem::take(&mut self.pending_inline);
        let decl_alignment = self.pending_alignment.take();
        let inherited_alignment = self
            .typedef_alignment
            .take()
            .map(|(_, alignment)| alignment);
        let own_alignment = decl_alignment.filter(|_| decl_alignment != inherited_alignment);
        if self.last_type_was_enum {
            // Availability annotations may follow a standalone enum body.
            // Leave attributes on declarations with a declarator for the
            // normal declarator parser to handle.
            self.consume_standalone_enum_attributes();
        }
        if self.at(&Token::Semicolon) && (base_type == CType::Struct || self.last_type_was_enum) {
            self.advance()?;
            return Ok(Declaration::TypedefDecl);
        }
        // Save struct tag before declarator parsing (params may overwrite last_struct_tag)
        let saved_struct_tag = if base_type == CType::Struct {
            self.last_struct_tag.clone()
        } else {
            None
        };
        let base_typedef_full_type = self.last_typedef_full_type.clone();

        let pre_attrs = self.consume_declaration_attributes()?;
        let decl_tree = self.parse_declarator_tree()?;
        let post_attrs = self.consume_declaration_attributes()?;
        if post_attrs.stack_pointer
            && self.typedef_scopes.len() == 1
            && self.tokens[spec_start..self.pos].contains(&Token::KWRegister)
        {
            if base_type.size() != CType::Pointer.size() || !self.at(&Token::Semicolon) {
                return Err(self.format_error(
                    "expected an uninitialized register long bound to the stack pointer",
                ));
            }
            sc = Some(StorageClass::FixedPointer(FixedPointer::Stack));
        }
        if let Some(reg) = post_attrs.riscv_pointer {
            if self.typedef_scopes.len() == 1
                && self.tokens[spec_start..self.pos].contains(&Token::KWRegister)
            {
                if !self.at(&Token::Semicolon) {
                    return Err(
                        self.format_error("a global register variable cannot have an initializer")
                    );
                }
                sc = Some(StorageClass::FixedPointer(reg));
            }
        }
        let first_alignment = [decl_alignment, pre_attrs.alignment, post_attrs.alignment]
            .into_iter()
            .flatten()
            .max();
        let first_noreturn = spec_noreturn || pre_attrs.noreturn || post_attrs.noreturn;
        let first_no_instrument =
            spec_no_instrument || std::mem::take(&mut self.pending_no_instrument_function);
        let decl_transparent_union = std::mem::take(&mut self.pending_transparent_union);
        let td_ft = base_typedef_full_type;
        self.last_typedef_full_type = None;
        let (name, full_type, decl_params) =
            Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
        let full_type = Self::apply_declarator_mode(
            full_type,
            post_attrs.mode.as_deref().or(pre_attrs.mode.as_deref()),
        );
        let full_type = self
            .apply_vector_size_attr(full_type, post_attrs.vector_size.or(pre_attrs.vector_size));

        // Replace Scalar(Struct) with FullType::Struct(tag) if applicable
        let full_type = if base_type == CType::Struct {
            if let Some(ref tag) = saved_struct_tag {
                if decl_transparent_union {
                    self.mark_pending_transparent_union(tag);
                }
                Self::replace_scalar_struct(&full_type, tag)
            } else {
                full_type
            }
        } else {
            full_type
        };

        if is_auto_type {
            if sc.as_ref().is_some_and(StorageClass::is_typedef)
                || decl_params.is_some()
                || full_type != FullType::Scalar(CType::Void)
            {
                return Err(self.format_error("__auto_type requires a single object declarator"));
            }
            let mut decl = self.make_auto_var_decl(name, sc, first_alignment)?;
            decl.volatile = qualifiers & 2 != 0;
            self.expect_token(Token::Semicolon)?;
            self.add_value_type(decl.name.clone(), self.var_decl_full_type(&decl)?)?;
            return Ok(Declaration::VarDecl(decl));
        }

        // Handle typedef declarations
        if sc.as_ref().is_some_and(StorageClass::is_typedef) {
            let full_type = decl_params
                .as_ref()
                .map(|info| Self::function_full_type(full_type.clone(), info))
                .unwrap_or(full_type);
            self.add_typedef(
                name,
                TypedefInfo {
                    qualifiers,
                    base_type: full_type.to_ctype(),
                    full_type: full_type.clone(),
                    struct_tag: saved_struct_tag.clone(),
                    is_enum: self.last_type_was_enum,
                    alignment: if Self::keeps_typedef_alignment(&full_type, td_ft.as_ref()) {
                        first_alignment
                    } else {
                        [own_alignment, pre_attrs.alignment, post_attrs.alignment]
                            .into_iter()
                            .flatten()
                            .max()
                    },
                },
            )?;
            while self.eat(&Token::Comma) {
                self.last_typedef_full_type = td_ft.clone();
                let decl_tree = self.parse_declarator_tree()?;
                let attrs = self.consume_declaration_attributes()?;
                let (name2, full_type2, decl_params2) =
                    Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                let full_type2 = Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                let full_type2 = self.apply_vector_size_attr(full_type2, attrs.vector_size);
                let full_type2 = if base_type == CType::Struct {
                    if let Some(ref tag) = saved_struct_tag {
                        Self::replace_scalar_struct(&full_type2, tag)
                    } else {
                        full_type2
                    }
                } else {
                    full_type2
                };
                let full_type2 = decl_params2
                    .as_ref()
                    .map(|info| Self::function_full_type(full_type2.clone(), info))
                    .unwrap_or(full_type2);
                self.add_typedef(
                    name2,
                    TypedefInfo {
                        qualifiers,
                        base_type: full_type2.to_ctype(),
                        full_type: full_type2,
                        struct_tag: saved_struct_tag.clone(),
                        is_enum: self.last_type_was_enum,
                        alignment: decl_alignment.max(attrs.alignment),
                    },
                )?;
            }
            self.expect_token(Token::Semicolon)?;
            return Ok(Declaration::TypedefDecl);
        }

        // Derive scalar metadata from the canonical FullType.
        let ctype = full_type.to_ctype();
        let pi = match &full_type {
            FullType::Pointer(inner) => {
                let (base, depth) = ptr_info_from_full(inner);
                Some((base, depth))
            }
            _ => None,
        };
        // Is it a function?
        if let Some(func_info) = decl_params {
            let func_info = if self.at(&Token::Semicolon)
                || self.at(&Token::OpenBrace)
                || self.at(&Token::Comma)
            {
                func_info
            } else {
                self.parse_old_style_param_declarations(func_info)?
            };
            self.add_value_type(
                name.clone(),
                Self::function_full_type(full_type.clone(), &func_info),
            )?;
            self.remember_base_qualifiers(&name, qualifiers);
            let param_value_types =
                Self::param_value_types(&func_info.params, &func_info.param_full_types);
            let volatile_params = self.volatile_params(&func_info.params);
            let body = if self.at(&Token::OpenBrace) {
                Some(self.parse_function_body_preserving_type_decls(
                    &name,
                    &param_value_types,
                    &func_info.param_vla_bounds,
                )?)
            } else {
                if self.eat(&Token::Comma) {
                    let mut extra = Vec::new();
                    loop {
                        let decl_tree = self.parse_declarator_tree()?;
                        let attrs = self.consume_declaration_attributes()?;
                        let (name2, full_type2, decl_params2) =
                            Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                        let full_type2 =
                            Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                        let full_type2 = self.apply_vector_size_attr(full_type2, attrs.vector_size);
                        let full_type2 = if base_type == CType::Struct {
                            if let Some(ref tag) = saved_struct_tag {
                                Self::replace_scalar_struct(&full_type2, tag)
                            } else {
                                full_type2
                            }
                        } else {
                            full_type2
                        };
                        let ctype2 = full_type2.to_ctype();
                        let pi2 = match &full_type2 {
                            FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                            _ => None,
                        };
                        if let Some(func_info2) = decl_params2 {
                            self.add_value_type(
                                name2.clone(),
                                Self::function_full_type(full_type2.clone(), &func_info2),
                            )?;
                            if let Some(alignment) = first_alignment {
                                self.remember_function_alignment(&name2, alignment.get());
                            }
                            extra.push(Declaration::FunDecl(FunctionDeclaration {
                                name: name2,
                                return_type: ctype2,
                                return_ptr_info: pi2,
                                return_full_type: Some(full_type2),
                                params: func_info2.params,
                                volatile_params: Vec::new(),
                                body: None,
                                storage_class: sc.clone(),
                                param_full_types: func_info2.param_full_types,
                                deprecated_params: func_info2.deprecated_params,
                                variadic: func_info2.variadic,
                                zero_fixed_variadic: func_info2.zero_fixed_variadic,
                                old_style: func_info2.old_style,
                                noreturn: first_noreturn,
                                no_instrument_function: first_no_instrument,
                                is_inline: spec_inline,
                                gnu_inline: false,
                            }));
                        } else {
                            let mut decl = self.make_var_decl(
                                name2,
                                &full_type2,
                                ctype2,
                                pi2,
                                sc.clone(),
                                decl_alignment.max(attrs.alignment),
                            )?;
                            decl.volatile = qualifiers & 2 != 0;
                            self.add_value_type(
                                decl.name.clone(),
                                self.var_decl_full_type(&decl)?,
                            )?;
                            self.remember_base_qualifiers(&decl.name, qualifiers);
                            extra.push(Declaration::VarDecl(decl));
                        }
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect_token(Token::Semicolon)?;
                    self.pending_declarations.extend(extra);
                } else {
                    self.expect_token(Token::Semicolon)?;
                }
                None
            };
            if let Some(alignment) = first_alignment {
                self.remember_function_alignment(&name, alignment.get());
            }
            if let Some(target) = self.pending_alias.take() {
                if body.is_some() {
                    return Err(self.format_error("function alias cannot have a body"));
                }
                let alias = self.target.show_symbol(&name);
                let symbol = self.target.show_symbol(&target);
                let public = !sc.as_ref().is_some_and(StorageClass::is_static)
                    && !self
                        .pending_symbol_attributes
                        .contains(&SymbolAttribute::Weak);
                let binding = if public {
                    format!(".globl {alias}\n")
                } else {
                    String::new()
                };
                self.pending_declarations.push(Self::toplevel_asm_marker(
                    format!("alias_{name}"),
                    format!("{binding}.set {alias}, {symbol}"),
                ));
            }
            if let Some(target) = self.pending_weakref.take() {
                if !sc.as_ref().is_some_and(StorageClass::is_static) || body.is_some() {
                    return Err(self.format_error("weakref requires a static function declaration"));
                }
                if self.init_function_names.insert(format!("weakref:{name}")) {
                    let alias = self.target.show_symbol(&name);
                    let symbol = self.target.show_symbol(&target);
                    let directive = match self.target.os {
                        crate::target::TargetOs::Linux => format!(".weakref {alias}, {symbol}"),
                        crate::target::TargetOs::MacOs => {
                            format!(".weak_reference {symbol}\n.set {alias}, {symbol}")
                        }
                    };
                    self.pending_declarations.push(Self::toplevel_asm_marker(
                        format!("weakref_{name}"),
                        directive,
                    ));
                }
            }
            for attribute in std::mem::take(&mut self.pending_symbol_attributes) {
                if self
                    .init_function_names
                    .insert(format!("{attribute:?}:{name}"))
                {
                    self.pending_declarations
                        .push(Self::symbol_marker(attribute, &name));
                }
            }
            if let Some(is_destructor) = self.pending_init_function.take() {
                if self.init_function_names.insert(name.clone()) {
                    self.pending_declarations
                        .push(Self::init_function_marker(&name, is_destructor));
                }
            }
            return Ok(Declaration::FunDecl(FunctionDeclaration {
                name,
                return_type: ctype,
                return_ptr_info: pi,
                return_full_type: Some(full_type.clone()),
                params: func_info.params,
                volatile_params,
                body,
                storage_class: sc,
                param_full_types: func_info.param_full_types,
                deprecated_params: func_info.deprecated_params,
                variadic: func_info.variadic,
                zero_fixed_variadic: func_info.zero_fixed_variadic,
                old_style: func_info.old_style,
                noreturn: first_noreturn,
                no_instrument_function: first_no_instrument,
                is_inline: spec_inline,
                gnu_inline: false,
            }));
        }

        // Check for function (in case declarator didn't catch params)
        if self.at(&Token::OpenParen) {
            self.expect_token(Token::OpenParen)?;
            let (
                params,
                param_fts,
                deprecated_params,
                variadic,
                zero_fixed_variadic,
                old_style,
                param_vla_bounds,
            ) = self.parse_param_list()?;
            self.expect_token(Token::CloseParen)?;
            let func_info = FunctionDeclaratorInfo {
                params,
                param_full_types: param_fts,
                deprecated_params,
                variadic,
                zero_fixed_variadic,
                old_style,
                param_vla_bounds,
            };
            let func_info = if self.at(&Token::Semicolon)
                || self.at(&Token::OpenBrace)
                || self.at(&Token::Comma)
            {
                func_info
            } else {
                self.parse_old_style_param_declarations(func_info)?
            };
            self.add_value_type(
                name.clone(),
                Self::function_full_type(full_type.clone(), &func_info),
            )?;
            self.remember_base_qualifiers(&name, qualifiers);
            let param_value_types =
                Self::param_value_types(&func_info.params, &func_info.param_full_types);
            let volatile_params = self.volatile_params(&func_info.params);
            let body = if self.at(&Token::OpenBrace) {
                Some(self.parse_function_body_preserving_type_decls(
                    &name,
                    &param_value_types,
                    &func_info.param_vla_bounds,
                )?)
            } else {
                if self.eat(&Token::Comma) {
                    let mut extra = Vec::new();
                    loop {
                        let decl_tree = self.parse_declarator_tree()?;
                        let attrs = self.consume_declaration_attributes()?;
                        let (name2, full_type2, decl_params2) =
                            Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                        let full_type2 =
                            Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                        let full_type2 = self.apply_vector_size_attr(full_type2, attrs.vector_size);
                        let full_type2 = if base_type == CType::Struct {
                            if let Some(ref tag) = saved_struct_tag {
                                Self::replace_scalar_struct(&full_type2, tag)
                            } else {
                                full_type2
                            }
                        } else {
                            full_type2
                        };
                        let ctype2 = full_type2.to_ctype();
                        let pi2 = match &full_type2 {
                            FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                            _ => None,
                        };
                        if let Some(func_info2) = decl_params2 {
                            self.add_value_type(
                                name2.clone(),
                                Self::function_full_type(full_type2.clone(), &func_info2),
                            )?;
                            extra.push(Declaration::FunDecl(FunctionDeclaration {
                                name: name2,
                                return_type: ctype2,
                                return_ptr_info: pi2,
                                return_full_type: Some(full_type2),
                                params: func_info2.params,
                                volatile_params: Vec::new(),
                                body: None,
                                storage_class: sc.clone(),
                                param_full_types: func_info2.param_full_types,
                                deprecated_params: func_info2.deprecated_params,
                                variadic: func_info2.variadic,
                                zero_fixed_variadic: func_info2.zero_fixed_variadic,
                                old_style: func_info2.old_style,
                                noreturn: first_noreturn,
                                no_instrument_function: first_no_instrument,
                                is_inline: spec_inline,
                                gnu_inline: false,
                            }));
                        } else {
                            let mut decl = self.make_var_decl(
                                name2,
                                &full_type2,
                                ctype2,
                                pi2,
                                sc.clone(),
                                decl_alignment.max(attrs.alignment),
                            )?;
                            decl.volatile = qualifiers & 2 != 0;
                            self.add_value_type(
                                decl.name.clone(),
                                self.var_decl_full_type(&decl)?,
                            )?;
                            self.remember_base_qualifiers(&decl.name, qualifiers);
                            extra.push(Declaration::VarDecl(decl));
                        }
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect_token(Token::Semicolon)?;
                    self.pending_declarations.extend(extra);
                } else {
                    self.expect_token(Token::Semicolon)?;
                }
                None
            };
            if let Some(alignment) = first_alignment {
                self.remember_function_alignment(&name, alignment.get());
            }
            return Ok(Declaration::FunDecl(FunctionDeclaration {
                name,
                return_type: ctype,
                return_ptr_info: pi,
                return_full_type: Some(full_type.clone()),
                params: func_info.params,
                volatile_params,
                body,
                storage_class: sc,
                param_full_types: func_info.param_full_types,
                deprecated_params: func_info.deprecated_params,
                variadic: func_info.variadic,
                zero_fixed_variadic: func_info.zero_fixed_variadic,
                old_style: func_info.old_style,
                noreturn: first_noreturn,
                no_instrument_function: first_no_instrument,
                is_inline: spec_inline,
                gnu_inline: false,
            }));
        }

        let mut first =
            self.make_var_decl(name, &full_type, ctype, pi, sc.clone(), first_alignment)?;
        first.volatile = qualifiers & 2 != 0;
        self.add_value_type(first.name.clone(), self.var_decl_full_type(&first)?)?;
        self.remember_base_qualifiers(&first.name, qualifiers);
        // Check for multiple declarators
        if self.eat(&Token::Comma) {
            let mut extra = Vec::new();
            loop {
                let decl_tree = self.parse_declarator_tree()?;
                let (name2, full_type2, decl_params2) =
                    Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                let attrs = self.consume_declaration_attributes()?;
                let post_alignment = attrs.alignment;
                let declarator_alignment = match (decl_alignment, post_alignment) {
                    (Some(current), Some(post)) => Some(current.max(post)),
                    (Some(current), None) => Some(current),
                    (None, Some(post)) => Some(post),
                    (None, None) => None,
                };
                let full_type2 = Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                let full_type2 = self.apply_vector_size_attr(full_type2, attrs.vector_size);
                let full_type2 = if base_type == CType::Struct {
                    if let Some(ref tag) = saved_struct_tag {
                        Self::replace_scalar_struct(&full_type2, tag)
                    } else {
                        full_type2
                    }
                } else {
                    full_type2
                };
                let ctype2 = full_type2.to_ctype();
                let pi2 = match &full_type2 {
                    FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                    _ => None,
                };
                if let Some(func_info2) = decl_params2 {
                    self.add_value_type(
                        name2.clone(),
                        Self::function_full_type(full_type2.clone(), &func_info2),
                    )?;
                    extra.push(Declaration::FunDecl(FunctionDeclaration {
                        name: name2,
                        return_type: ctype2,
                        return_ptr_info: pi2,
                        return_full_type: Some(full_type2),
                        params: func_info2.params,
                        volatile_params: Vec::new(),
                        body: None,
                        storage_class: sc.clone(),
                        param_full_types: func_info2.param_full_types,
                        deprecated_params: func_info2.deprecated_params,
                        variadic: func_info2.variadic,
                        zero_fixed_variadic: func_info2.zero_fixed_variadic,
                        old_style: func_info2.old_style,
                        noreturn: first_noreturn,
                        no_instrument_function: first_no_instrument,
                        is_inline: spec_inline,
                        gnu_inline: false,
                    }));
                } else {
                    let mut decl = self.make_var_decl(
                        name2,
                        &full_type2,
                        ctype2,
                        pi2,
                        sc.clone(),
                        declarator_alignment,
                    )?;
                    decl.volatile = qualifiers & 2 != 0;
                    self.add_value_type(decl.name.clone(), self.var_decl_full_type(&decl)?)?;
                    self.remember_base_qualifiers(&decl.name, qualifiers);
                    extra.push(Declaration::VarDecl(decl));
                }
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect_token(Token::Semicolon)?;
            self.pending_declarations.extend(extra);
        } else {
            self.expect_token(Token::Semicolon)?;
        }
        Ok(Declaration::VarDecl(first))
    }

    #[cfg(test)]
    pub(super) fn parse_var_declaration(&mut self) -> ParseResult<VarDeclaration> {
        let spec_start = self.pos;
        let (sc, base_type) = self.parse_specifiers()?;
        let qualifiers = self.qualifier_mask(&self.tokens[spec_start..self.pos]);
        let is_auto_type = std::mem::take(&mut self.pending_auto_type);
        let _spec_noreturn = std::mem::take(&mut self.pending_noreturn);
        let _spec_inline = std::mem::take(&mut self.pending_inline);
        let decl_alignment = self.pending_alignment.take();
        let (name, full_type, _) = self.parse_declarator_full(base_type)?;
        let post_alignment = self.consume_alignment_specifiers()?;
        let decl_alignment = match (decl_alignment, post_alignment) {
            (Some(current), Some(post)) => Some(current.max(post)),
            (Some(current), None) => Some(current),
            (None, Some(post)) => Some(post),
            (None, None) => None,
        };
        let full_type = if base_type == CType::Struct {
            if let Some(ref tag) = self.last_struct_tag {
                Self::replace_scalar_struct(&full_type, tag)
            } else {
                full_type
            }
        } else {
            full_type
        };
        if is_auto_type {
            if full_type != FullType::Scalar(CType::Void) {
                return Err(self.format_error("__auto_type requires a single object declarator"));
            }
            let mut decl = self.make_auto_var_decl(name, sc, decl_alignment)?;
            decl.volatile = qualifiers & 2 != 0;
            self.expect_token(Token::Semicolon)?;
            self.add_value_type(decl.name.clone(), self.var_decl_full_type(&decl)?)?;
            return Ok(decl);
        }
        let ctype = full_type.to_ctype();
        let pi = match &full_type {
            FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
            _ => None,
        };
        // A statement expression in the initializer can declare its own variables.
        let cleanup = self.pending_cleanup.take();
        let init = if self.eat(&Token::Assign) {
            if self.at(&Token::OpenBrace) {
                Some(self.parse_array_init()?)
            } else {
                Some(self.parse_expression()?)
            }
        } else {
            None
        };
        let full_type = self.infer_unsized_array_type(full_type, init.as_ref())?;
        let array_dims = Self::extract_array_dims(&full_type);
        if ctype == CType::Void && array_dims.is_none() {
            return Err(self.format_error("cannot declare variable with void type"));
        }
        self.expect_token(Token::Semicolon)?;
        self.add_value_type(name.clone(), full_type.clone())?;
        Ok(VarDeclaration {
            name,
            var_type: if array_dims.is_some() {
                let mut t = &full_type;
                while let FullType::Array { elem, .. } = t {
                    t = elem;
                }
                t.to_ctype()
            } else {
                ctype
            },
            ptr_info: pi,
            array_dims,
            decl_full_type: Some(full_type.clone()),
            init,
            storage_class: sc,
            alignment: decl_alignment,
            alias: self.pending_alias.take(),
            cleanup,
            volatile: qualifiers & 2 != 0,
        })
    }

    fn volatile_params(&self, params: &[ParamDecl]) -> Vec<usize> {
        if !self.at(&Token::OpenBrace) || self.pending_param_qualifiers.is_empty() {
            return Vec::new();
        }
        params
            .iter()
            .enumerate()
            .filter_map(|(i, (name, _, _))| {
                self.pending_param_qualifiers
                    .get(name)
                    .is_some_and(|mask| mask & 2 != 0)
                    .then_some(i)
            })
            .collect()
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn parse_param_list(
        &mut self,
    ) -> ParseResult<(
        Vec<ParamDecl>,
        Vec<FullType>,
        Vec<DeprecatedParam>,
        bool,
        bool,
        bool,
        Vec<VarDeclaration>,
    )> {
        if self.param_parse_depth == 0 {
            self.pending_param_qualifiers.clear();
        }
        // "void" or empty or "int x, long y, ..."
        if self.at(&Token::KWVoid)
            && self.pos + 1 < self.tokens.len()
            && self.tokens[self.pos + 1] == Token::CloseParen
        {
            self.advance()?;
            return Ok((
                Vec::new(),
                Vec::new(),
                Vec::new(),
                false,
                false,
                false,
                Vec::new(),
            ));
        }
        if self.at(&Token::CloseParen) {
            return Ok((
                Vec::new(),
                Vec::new(),
                Vec::new(),
                true,
                false,
                false,
                Vec::new(),
            ));
        }
        if self.eat(&Token::Ellipsis) {
            return Ok((
                Vec::new(),
                Vec::new(),
                Vec::new(),
                true,
                true,
                false,
                Vec::new(),
            ));
        }
        if let Some(Token::Identifier(name)) = self.peek().cloned() {
            if !self.is_type_keyword(&Token::Identifier(name.clone())) {
                let mut params = Vec::new();
                let mut param_fts = Vec::new();
                loop {
                    let name = self.parse_identifier()?;
                    params.push((name, CType::Int, None));
                    param_fts.push(FullType::Scalar(CType::Int));
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                return Ok((
                    params,
                    param_fts,
                    Vec::new(),
                    false,
                    false,
                    true,
                    Vec::new(),
                ));
            }
        }
        let mut params = Vec::new();
        let mut param_fts = Vec::new();
        let mut deprecated_params = Vec::new();
        let mut param_vla_bounds = Vec::new();
        let parse_one_param = |s: &mut Self,
                               fts: &mut Vec<FullType>,
                               vla_bounds: &mut Vec<VarDeclaration>|
         -> ParseResult<(ParamDecl, Option<DeprecatedParam>)> {
            s.pending_deprecated_param = None;
            // Array parameters decay to pointers. Their empty bounds belong to
            // the parameter declarator, not an enclosing aggregate member.
            let enclosing_flexible_bound = s.pending_flexible_array_bound;
            s.pending_flexible_array_bound = false;
            s.param_parse_depth += 1;
            let enclosing_bounds = std::mem::take(&mut s.pending_param_vla_bounds);
            let start = s.pos;
            let base = s.parse_type()?;
            // Capture the base type's typedef/tag before the declarator: a
            // function-pointer declarator's own parameter list overwrites them.
            let td_ft = s.last_typedef_full_type.take();
            let base_struct_tag = s.last_struct_tag.clone();
            // Use abstract declarator parsing (name optional) for params
            let tree = s.parse_declarator_tree_inner(true)?;
            let qualifiers = s.qualifier_mask(&s.tokens[start..s.pos]);
            s.consume_declarator_qualifiers()?;
            s.param_parse_depth -= 1;
            s.pending_flexible_array_bound = enclosing_flexible_bound;
            let deprecated_message = s.pending_deprecated_param.take();
            let (name, full_type, decl_params) =
                Self::process_declarator(&tree, base, td_ft.as_ref());
            let full_type = decl_params
                .as_ref()
                .map(|info| Self::function_full_type(full_type.clone(), info))
                .unwrap_or(full_type);
            vla_bounds.append(&mut s.pending_param_vla_bounds);
            s.pending_param_vla_bounds = enclosing_bounds;
            // Generate a dummy name for unnamed params
            let name = if name.is_empty() {
                format!("__unnamed_{}", s.pos)
            } else {
                name
            };
            let deprecated = deprecated_message.map(|message| DeprecatedParam {
                name: name.clone(),
                message,
            });
            // Replace Scalar(Struct) with FullType::Struct(tag)
            let full_type = if base == CType::Struct {
                if let Some(ref tag) = base_struct_tag {
                    Self::replace_scalar_struct(&full_type, tag)
                } else {
                    full_type
                }
            } else {
                full_type
            };
            // Array parameters decay to pointers (first dimension dropped)
            let ft = match full_type {
                FullType::Array { elem, .. } => FullType::Pointer(elem),
                FullType::Function { .. } => FullType::Pointer(Box::new(full_type)),
                other => other,
            };
            if s.param_parse_depth == 0 && qualifiers != 0 {
                s.pending_param_qualifiers.insert(name.clone(), qualifiers);
            }
            fts.push(ft.clone());
            let t = ft.to_ctype();
            let pi = match &ft {
                FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                _ => None,
            };
            Ok(((name, t, pi), deprecated))
        };
        let (param, deprecated) = parse_one_param(self, &mut param_fts, &mut param_vla_bounds)?;
        if let Some(deprecated) = deprecated {
            deprecated_params.push(deprecated);
        }
        params.push(param);
        let mut variadic = false;
        while self.eat(&Token::Comma) {
            // Check for ... (variadic)
            if self.eat(&Token::Ellipsis) {
                variadic = true;
                break;
            }
            let (param, deprecated) = parse_one_param(self, &mut param_fts, &mut param_vla_bounds)?;
            if let Some(deprecated) = deprecated {
                deprecated_params.push(deprecated);
            }
            params.push(param);
        }
        Ok((
            params,
            param_fts,
            deprecated_params,
            variadic,
            false,
            false,
            param_vla_bounds,
        ))
    }

    pub(super) fn parse_old_style_param_declarations(
        &mut self,
        mut info: FunctionDeclaratorInfo,
    ) -> ParseResult<FunctionDeclaratorInfo> {
        info.old_style = true;
        info.zero_fixed_variadic = false;
        self.param_parse_depth += 1;
        let enclosing_bounds = std::mem::take(&mut self.pending_param_vla_bounds);
        while !self.at(&Token::OpenBrace) {
            let start = self.pos;
            let (_sc, base_type) = self.parse_specifiers()?;
            let qualifiers = self.qualifier_mask(&self.tokens[start..self.pos]);
            let td_ft = self.last_typedef_full_type.take();
            let base_struct_tag = self.last_struct_tag.clone();
            loop {
                let decl_tree = self.parse_declarator_tree()?;
                let (name, full_type, decl_params) =
                    Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                // Function parameters decay to pointers below, just as in a prototype.
                let full_type = decl_params
                    .as_ref()
                    .map(|info| Self::function_full_type(full_type.clone(), info))
                    .unwrap_or(full_type);
                let full_type = if base_type == CType::Struct {
                    if let Some(ref tag) = base_struct_tag {
                        Self::replace_scalar_struct(&full_type, tag)
                    } else {
                        full_type
                    }
                } else {
                    full_type
                };
                if qualifiers != 0 {
                    self.pending_param_qualifiers
                        .insert(name.clone(), qualifiers);
                }
                let Some(index) = info.params.iter().position(|(param, _, _)| param == &name)
                else {
                    return Err(self.format_error(&format!(
                        "old-style parameter declaration for unknown parameter '{}'",
                        name
                    )));
                };
                let ft = match full_type {
                    FullType::Array { elem, .. } => FullType::Pointer(elem),
                    FullType::Function { .. } => FullType::Pointer(Box::new(full_type)),
                    other => other,
                };
                let ty = ft.to_ctype();
                let pi = match &ft {
                    FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                    _ => None,
                };
                if ft == FullType::Scalar(CType::Float) {
                    // Unprototyped calls promote float arguments to double, so the
                    // parameter is received as a double and narrowed in the body.
                    self.pending_kr_float_params.push(name.clone());
                    info.params[index] = (format!("__rnqcc_kr_{name}"), CType::Double, None);
                    info.param_full_types[index] = FullType::Scalar(CType::Double);
                } else {
                    info.params[index] = (name, ty, pi);
                    info.param_full_types[index] = ft;
                }
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect_token(Token::Semicolon)?;
        }
        self.param_parse_depth -= 1;
        info.param_vla_bounds
            .append(&mut self.pending_param_vla_bounds);
        self.pending_param_vla_bounds = enclosing_bounds;
        Ok(info)
    }

    fn parse_label_name(&mut self) -> ParseResult<String> {
        let name = self.parse_identifier()?;
        Ok(self
            .local_labels
            .iter()
            .rev()
            .find_map(|scope| scope.get(&name))
            .cloned()
            .unwrap_or(name))
    }

    pub(super) fn parse_identifier(&mut self) -> ParseResult<String> {
        match self.advance()? {
            Token::Identifier(name) => Ok(name),
            other => {
                self.pos -= 1;
                Err(self.format_error(&format!("expected identifier, found {:?}", other)))
            }
        }
    }

    // --------------------------------------------------------
    // Blocks and block items
    // --------------------------------------------------------

    pub(super) fn parse_block(&mut self) -> ParseResult<Block> {
        self.parse_block_with_values(&[])
    }

    // Consecutive labels with no intervening statements share a target.
    // Reuse the range representation before creating a label and a branch
    // per value. Nonnegative int literals keep their order under all the
    // supported integer promotions of the controlling expression.
    fn extend_case_range(previous: Option<&mut BlockItem>, next: &BlockItem) -> bool {
        let BlockItem::Statement(Statement::Case {
            value: Exp::Constant(next),
            end_value: None,
            body,
            ..
        }) = next
        else {
            return false;
        };
        if !matches!(body.as_ref(), Statement::Null) {
            return false;
        }
        let Some(BlockItem::Statement(Statement::Case {
            value: Exp::Constant(first),
            end_value,
            body,
            ..
        })) = previous
        else {
            return false;
        };
        let last = match end_value {
            Some(Exp::Constant(last)) => *last,
            None => *first,
            _ => return false,
        };
        if !matches!(body.as_ref(), Statement::Null)
            || *first < 0
            || *first > last
            || *next > i32::MAX as i64
            || last.checked_add(1) != Some(*next)
        {
            return false;
        }
        *end_value = Some(Exp::Constant(*next));
        true
    }

    pub(super) fn parse_scoped_block_items(&mut self) -> ParseResult<Block> {
        // An expression in a declaration's initializer may open another
        // block. Its first statement must not consume the enclosing type.
        let outer_structs = std::mem::take(&mut self.pending_struct_decls);
        let mut items = Vec::new();
        while !self.at(&Token::CloseBrace) {
            if self.peek().is_none() {
                return Err(self.format_error("expected CloseBrace but found end of input"));
            }
            let location = self.locations.get(self.pos).copied();
            let item = if self.is_block_label_start() {
                BlockItem::Statement(self.parse_block_label_statement()?)
            } else {
                self.parse_block_item()?
            };
            items.append(&mut self.pending_pre_block_items);
            // Emit any pending struct/union definitions from type specifier parsing
            for sd in self.pending_struct_decls.drain(..) {
                items.push(BlockItem::Declaration(Declaration::StructDecl(sd)));
            }
            if !Self::extend_case_range(items.last_mut(), &item) {
                if let Some(location) = location {
                    items.push(BlockItem::SourceLine(location));
                }
                items.push(item);
            }
            // Emit extra items from multi-declarator parsing
            items.append(&mut self.pending_block_items);
        }
        self.pending_struct_decls = outer_structs;
        Ok(items)
    }

    pub(super) fn is_block_label_start(&self) -> bool {
        matches!(self.peek(), Some(Token::KWCase | Token::KWDefault))
    }

    pub(super) fn parse_block_label_statement(&mut self) -> ParseResult<Statement> {
        match self.peek() {
            Some(Token::KWCase) => {
                self.advance()?;
                let value = self.parse_expression()?;
                let end_value = if self.eat(&Token::Ellipsis) {
                    Some(self.parse_expression()?)
                } else {
                    None
                };
                self.expect_token(Token::Colon)?;
                Ok(Statement::Case {
                    value,
                    end_value,
                    body: Box::new(Statement::Null),
                    label: String::new(),
                })
            }
            Some(Token::KWDefault) => {
                self.advance()?;
                self.expect_token(Token::Colon)?;
                Ok(Statement::Default {
                    body: Box::new(Statement::Null),
                    label: String::new(),
                })
            }
            other => Err(self.format_error(&format!("expected block label, found {:?}", other))),
        }
    }

    pub(super) fn parse_block_with_values(
        &mut self,
        initial_values: &[(String, FullType)],
    ) -> ParseResult<Block> {
        self.expect_token(Token::OpenBrace)?;
        self.push_typedef_scope();
        for (name, full_type) in initial_values {
            self.add_value_type(name.clone(), full_type.clone())?;
        }
        let items = match self.parse_scoped_block_items() {
            Ok(items) => items,
            Err(err) => {
                self.pop_typedef_scope();
                return Err(err);
            }
        };
        self.expect_token(Token::CloseBrace)?;
        self.pop_typedef_scope();
        Ok(items)
    }

    pub(super) fn parse_function_body_with_values(
        &mut self,
        function_name: &str,
        initial_values: &[(String, FullType)],
        param_vla_bounds: &[VarDeclaration],
    ) -> ParseResult<Block> {
        // Preserve the declarator independently of the first statement, even
        // for empty definitions, multi-line signatures and included files.
        let definition = if self.locations.is_empty() {
            None
        } else {
            let name_index = self.tokens[..self.pos]
                .iter()
                .rposition(|tok| matches!(tok, Token::Identifier(name) if name == function_name))
                .unwrap_or(self.pos);
            self.locations.get(name_index).copied()
        };
        let previous = self
            .current_function_name
            .replace(function_name.to_string());
        self.expect_token(Token::OpenBrace)?;
        self.push_typedef_scope();
        for bound in param_vla_bounds {
            self.add_value_type(bound.name.clone(), FullType::Scalar(CType::Long))?;
        }
        let kr_float_params = std::mem::take(&mut self.pending_kr_float_params);
        for name in &kr_float_params {
            self.add_value_type(name.clone(), FullType::Scalar(CType::Float))?;
        }
        let qualifiers = std::mem::take(&mut self.pending_param_qualifiers);
        for (name, full_type) in initial_values {
            self.add_value_type(name.clone(), full_type.clone())?;
            if let Some(&mask) = qualifiers.get(name) {
                self.remember_base_qualifiers(name, mask);
            }
        }
        let result = match self.parse_scoped_block_items() {
            Ok(mut block) => {
                let bounds = param_vla_bounds.iter().cloned();
                block.splice(
                    0..0,
                    bounds.map(|bound| BlockItem::Declaration(Declaration::VarDecl(bound))),
                );
                for name in kr_float_params.iter().rev() {
                    block.insert(
                        0,
                        BlockItem::Declaration(Declaration::VarDecl(VarDeclaration {
                            name: name.clone(),
                            var_type: CType::Float,
                            ptr_info: None,
                            array_dims: None,
                            decl_full_type: Some(FullType::Scalar(CType::Float)),
                            init: Some(Exp::Cast(
                                CType::Float,
                                Some(FullType::Scalar(CType::Float)),
                                Box::new(Exp::Var(format!("__rnqcc_kr_{name}"))),
                            )),
                            storage_class: None,
                            alignment: None,
                            alias: None,
                            cleanup: None,
                            volatile: false,
                        })),
                    );
                }
                if let Some(pos) = definition {
                    block.insert(0, BlockItem::SourceLine(pos));
                }
                match self.expect_token(Token::CloseBrace) {
                    Ok(()) => Ok(block),
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        };
        self.pop_typedef_scope();
        self.current_function_name = previous;
        result
    }

    pub(super) fn parse_function_body_preserving_type_decls(
        &mut self,
        function_name: &str,
        initial_values: &[(String, FullType)],
        param_vla_bounds: &[VarDeclaration],
    ) -> ParseResult<Block> {
        let mut pending_type_decls = std::mem::take(&mut self.pending_struct_decls);
        let attributes = std::mem::take(&mut self.pending_symbol_attributes);
        let body =
            self.parse_function_body_with_values(function_name, initial_values, param_vla_bounds)?;
        self.pending_symbol_attributes = attributes;
        pending_type_decls.append(&mut self.pending_struct_decls);
        self.pending_struct_decls = pending_type_decls;
        Ok(body)
    }

    pub(super) fn parse_statement_expression(&mut self) -> ParseResult<Exp> {
        self.expect_token(Token::OpenParen)?;
        self.expect_token(Token::OpenBrace)?;
        self.push_typedef_scope();
        let mut block = match self.parse_scoped_block_items() {
            Ok(items) => items,
            Err(err) => {
                self.pop_typedef_scope();
                return Err(err);
            }
        };
        self.expect_token(Token::CloseBrace)?;
        // A final labeled expression still supplies the statement expression's value.
        while matches!(
            block.last(),
            Some(BlockItem::Statement(Statement::Label(_, _)))
        ) {
            let Some(BlockItem::Statement(Statement::Label(name, body))) = block.pop() else {
                unreachable!()
            };
            block.push(BlockItem::Statement(Statement::Label(
                name,
                Box::new(Statement::Null),
            )));
            block.push(BlockItem::Statement(*body));
        }
        let (result, result_type) = match block.pop() {
            Some(BlockItem::Statement(Statement::Expression(exp))) => {
                let full_type = self.typeof_expression(&exp)?;
                (Some(Box::new(exp)), Some(full_type))
            }
            Some(item) => {
                block.push(item);
                (None, None)
            }
            None => (None, None),
        };
        self.pop_typedef_scope();
        self.expect_token(Token::CloseParen)?;
        Ok(Exp::StatementExpr(block, result, result_type))
    }

    pub(super) fn is_declaration_start(&self) -> bool {
        match self.peek() {
            Some(Token::KWInt)
            | Some(Token::KWLong)
            | Some(Token::KWUnsigned)
            | Some(Token::KWSigned)
            | Some(Token::KWDouble)
            | Some(Token::KWFloat)
            | Some(Token::KWVoid)
            | Some(Token::KWChar)
            | Some(Token::KWStruct)
            | Some(Token::KWUnion)
            | Some(Token::KWAlignOf)
            | Some(Token::KWAlignAs)
            | Some(Token::KWEnum)
            | Some(Token::KWStatic)
            | Some(Token::KWExtern)
            | Some(Token::KWTypedef)
            | Some(Token::KWConst)
            | Some(Token::KWVolatile)
            | Some(Token::KWAtomic)
            | Some(Token::KWThreadLocal)
            | Some(Token::KWStaticAssert)
            | Some(Token::KWInline)
            | Some(Token::KWRegister)
            | Some(Token::KWAuto)
            | Some(Token::KWRestrict)
            | Some(Token::KWBool)
            | Some(Token::KWShort)
            | Some(Token::KWTypeOf)
            | Some(Token::KWTypeOfUnqual)
            | Some(Token::KWAutoType)
            | Some(Token::AttributeAligned(_))
            | Some(Token::AttributeAlignedNoreturn(_))
            | Some(Token::AttributePacked)
            | Some(Token::AttributePackedAligned(_))
            | Some(Token::AttributePackedAlignedNoreturn(_))
            | Some(Token::AttributeTransparentUnion)
            | Some(Token::AttributeNoreturn)
            | Some(Token::AttributeNoInstrumentFunction)
            | Some(Token::AttributeCleanup(_))
            | Some(Token::AttributeInitFunction(_))
            | Some(Token::AttributeSymbol(_))
            | Some(Token::AttributeGnuInline)
            | Some(Token::AttributeMode(_))
            | Some(Token::AttributeVectorSize(_) | Token::AttributeVectorLanes(_))
            | Some(Token::AttributeScalarStorageOrderReverse)
            | Some(Token::KWNoreturn) => true,
            Some(Token::Identifier(name)) => {
                name == "_BitInt"
                    || (name == "constexpr"
                        && !self.is_typedef_name(name)
                        && self.lookup_value_type(name).is_none())
                    || (name == "bool" && self.lookup_value_type(name).is_none())
                    || self.is_typedef_name(name)
                    || Self::is_builtin_int128_type_name(name)
                    || Self::is_complex_type_name(name)
                    || Self::is_builtin_float_type_name(name)
                    || Self::is_gnu_qualifier_name(name)
            }
            _ => false,
        }
    }

    pub(super) fn parse_block_item(&mut self) -> ParseResult<BlockItem> {
        self.hoist_storage_class_after_tag_body();
        // Labels have a separate namespace, even when a typedef is visible.
        let label = matches!(self.peek(), Some(Token::Identifier(_)))
            && self.tokens.get(self.pos + 1) == Some(&Token::Colon);
        if !label && self.is_declaration_start() {
            if self.at(&Token::KWStaticAssert) {
                self.parse_static_assert_declaration()?;
                return Ok(BlockItem::Declaration(Declaration::TypedefDecl));
            }
            // Check for standalone enum declaration: enum Tag { ... };
            if self.at(&Token::KWEnum) {
                let save_pos = self.pos;
                self.advance()?;
                if let Some(Token::Identifier(_)) = self.peek() {
                    self.advance()?;
                }
                if self.at(&Token::OpenBrace) {
                    self.pos = save_pos;
                    let (_sc, _base_type) = self.parse_specifiers()?;
                    self.last_typedef_full_type = None;
                    self.consume_standalone_enum_attributes();
                    if self.at(&Token::Semicolon) {
                        self.advance()?;
                        return Ok(BlockItem::Declaration(Declaration::TypedefDecl));
                    }
                    self.pos = save_pos;
                } else {
                    self.pos = save_pos;
                }
            }
            // Check for standalone struct/union declaration: struct tag { ... };
            if self.at(&Token::KWStruct) || self.at(&Token::KWUnion) {
                let is_union = self.at(&Token::KWUnion);
                let save_pos = self.pos;
                self.advance()?; // consume 'struct' or 'union'
                                 // Only check for standalone decl if next token is an identifier (not anonymous)
                let prefix_attrs = self.consume_aggregate_attributes()?;
                if let Some(Token::Identifier(_)) = self.peek() {
                    let tag = self.parse_identifier()?;
                    if self.at(&Token::OpenBrace) {
                        let members = self.parse_struct_members(&tag)?;
                        let suffix_attrs = self.consume_aggregate_attributes()?;
                        self.validate_flexible_array_members(&members, is_union)?;
                        if self.at(&Token::Semicolon) {
                            self.advance()?;
                            let attrs =
                                Self::merge_aggregate_attributes(prefix_attrs, suffix_attrs);
                            let declaration = StructDeclaration {
                                tag: tag.clone(),
                                members,
                                is_union,
                                transparent_union: attrs.transparent_union,
                                packed: attrs.packed,
                                alignment: attrs.alignment,
                                reverse_storage_order: attrs.reverse_storage_order,
                            };
                            self.record_struct_definition(&declaration)?;
                            return Ok(BlockItem::Declaration(Declaration::StructDecl(
                                declaration,
                            )));
                        }
                    } else if self.at(&Token::Semicolon) {
                        self.advance()?;
                        return Ok(BlockItem::Declaration(Declaration::StructDecl(
                            StructDeclaration {
                                tag,
                                members: vec![],
                                is_union,
                                transparent_union: prefix_attrs.transparent_union,
                                packed: prefix_attrs.packed,
                                alignment: prefix_attrs.alignment,
                                reverse_storage_order: prefix_attrs.reverse_storage_order,
                            },
                        )));
                    }
                }
                // Not a standalone decl — put back and let parse_specifiers handle it
                self.pos = save_pos;
            }
            let spec_start = self.pos;
            let (mut sc, base_type) = self.parse_specifiers()?;
            let qualifiers = self.qualifier_mask(&self.tokens[spec_start..self.pos]);
            sc = self.consume_post_type_storage_class(sc)?;
            let is_auto_type = std::mem::take(&mut self.pending_auto_type);
            let spec_noreturn = std::mem::take(&mut self.pending_noreturn);
            let spec_no_instrument = std::mem::take(&mut self.pending_no_instrument_function);
            let spec_inline = std::mem::take(&mut self.pending_inline);
            let decl_alignment = self.pending_alignment.take();
            let inherited_alignment = self
                .typedef_alignment
                .take()
                .map(|(_, alignment)| alignment);
            let own_alignment = decl_alignment.filter(|_| decl_alignment != inherited_alignment);
            let saved_struct_tag = if base_type == CType::Struct {
                self.last_struct_tag.clone()
            } else {
                None
            };
            let base_typedef_full_type = self.last_typedef_full_type.clone();
            let pre_attrs = self.consume_declaration_attributes()?;
            // A prefix attribute applies to every declarator in the group.
            // A suffix attribute belongs only to the preceding name.
            let group_cleanup = self.pending_cleanup.clone();
            let decl_tree = self.parse_declarator_tree()?;
            let td_ft = base_typedef_full_type;
            self.last_typedef_full_type = None;
            let (name, full_type, decl_params) =
                Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
            let post_attrs = self.consume_declaration_attributes()?;
            let register_decl = self.tokens[spec_start..self.pos].contains(&Token::KWRegister);
            let binding = |reg: Option<char>| {
                reg.filter(|_| register_decl)
                    .map(StorageClass::ArgumentRegister)
                    .or_else(|| sc.clone())
            };
            let full_type = Self::apply_declarator_mode(
                full_type,
                post_attrs.mode.as_deref().or(pre_attrs.mode.as_deref()),
            );
            let full_type = self.apply_vector_size_attr(
                full_type,
                post_attrs.vector_size.or(pre_attrs.vector_size),
            );
            let decl_alignment = [decl_alignment, pre_attrs.alignment, post_attrs.alignment]
                .into_iter()
                .flatten()
                .max();
            let decl_noreturn = spec_noreturn || pre_attrs.noreturn || post_attrs.noreturn;
            let decl_no_instrument =
                spec_no_instrument || std::mem::take(&mut self.pending_no_instrument_function);
            let decl_transparent_union = std::mem::take(&mut self.pending_transparent_union);
            // Replace Scalar(Struct) with FullType::Struct(tag)
            let full_type = if base_type == CType::Struct {
                if let Some(ref tag) = saved_struct_tag {
                    if decl_transparent_union {
                        self.mark_pending_transparent_union(tag);
                    }
                    Self::replace_scalar_struct(&full_type, tag)
                } else {
                    full_type
                }
            } else {
                full_type
            };

            if is_auto_type {
                if sc.as_ref().is_some_and(StorageClass::is_typedef)
                    || decl_params.is_some()
                    || full_type != FullType::Scalar(CType::Void)
                {
                    return Err(
                        self.format_error("__auto_type requires a single object declarator")
                    );
                }
                let mut decl = self.make_auto_var_decl(name, sc, decl_alignment)?;
                decl.volatile = qualifiers & 2 != 0;
                self.expect_token(Token::Semicolon)?;
                self.add_value_type(decl.name.clone(), self.var_decl_full_type(&decl)?)?;
                return Ok(BlockItem::Declaration(Declaration::VarDecl(decl)));
            }

            // Handle typedef declarations
            if sc.as_ref().is_some_and(StorageClass::is_typedef) {
                let full_type = decl_params
                    .as_ref()
                    .map(|info| Self::function_full_type(full_type.clone(), info))
                    .unwrap_or(full_type);
                self.add_typedef(
                    name,
                    TypedefInfo {
                        qualifiers,
                        base_type: full_type.to_ctype(),
                        full_type: full_type.clone(),
                        struct_tag: saved_struct_tag.clone(),
                        is_enum: self.last_type_was_enum,
                        alignment: if Self::keeps_typedef_alignment(&full_type, td_ft.as_ref()) {
                            decl_alignment
                        } else {
                            [own_alignment, pre_attrs.alignment, post_attrs.alignment]
                                .into_iter()
                                .flatten()
                                .max()
                        },
                    },
                )?;
                while self.eat(&Token::Comma) {
                    let tree = self.parse_declarator_tree()?;
                    let attrs = self.consume_declaration_attributes()?;
                    let (name, full_type, info) =
                        Self::process_declarator(&tree, base_type, td_ft.as_ref());
                    let full_type = Self::apply_declarator_mode(full_type, attrs.mode.as_deref());
                    let full_type = self.apply_vector_size_attr(full_type, attrs.vector_size);
                    let full_type = if base_type == CType::Struct {
                        saved_struct_tag.as_ref().map_or(full_type.clone(), |tag| {
                            Self::replace_scalar_struct(&full_type, tag)
                        })
                    } else {
                        full_type
                    };
                    let full_type = info
                        .as_ref()
                        .map(|info| Self::function_full_type(full_type.clone(), info))
                        .unwrap_or(full_type);
                    self.add_typedef(
                        name,
                        TypedefInfo {
                            qualifiers,
                            base_type: full_type.to_ctype(),
                            full_type,
                            struct_tag: saved_struct_tag.clone(),
                            is_enum: self.last_type_was_enum,
                            alignment: decl_alignment.max(attrs.alignment),
                        },
                    )?;
                }
                self.expect_token(Token::Semicolon)?;
                return Ok(BlockItem::Declaration(Declaration::TypedefDecl));
            }

            let ctype = full_type.to_ctype();
            let pi = match &full_type {
                FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                _ => None,
            };

            if decl_params.is_some() || self.at(&Token::OpenParen) {
                let func_info = if let Some(info) = decl_params {
                    info
                } else {
                    self.expect_token(Token::OpenParen)?;
                    let (
                        params,
                        param_full_types,
                        deprecated_params,
                        variadic,
                        zero_fixed_variadic,
                        old_style,
                        param_vla_bounds,
                    ) = self.parse_param_list()?;
                    self.expect_token(Token::CloseParen)?;
                    FunctionDeclaratorInfo {
                        params,
                        param_full_types,
                        deprecated_params,
                        variadic,
                        zero_fixed_variadic,
                        old_style,
                        param_vla_bounds,
                    }
                };
                let func_info = if self.at(&Token::Semicolon)
                    || self.at(&Token::OpenBrace)
                    || self.at(&Token::Comma)
                {
                    func_info
                } else {
                    self.parse_old_style_param_declarations(func_info)?
                };

                self.add_value_type(
                    name.clone(),
                    Self::function_full_type(full_type.clone(), &func_info),
                )?;
                for attribute in std::mem::take(&mut self.pending_symbol_attributes) {
                    if attribute == SymbolAttribute::Error
                        && self
                            .init_function_names
                            .insert(format!("{attribute:?}:{name}"))
                    {
                        self.pending_declarations
                            .push(Self::symbol_marker(attribute, &name));
                    }
                }
                let param_value_types =
                    Self::param_value_types(&func_info.params, &func_info.param_full_types);
                let volatile_params = self.volatile_params(&func_info.params);
                let body = if self.at(&Token::OpenBrace) {
                    Some(self.parse_function_body_preserving_type_decls(
                        &name,
                        &param_value_types,
                        &func_info.param_vla_bounds,
                    )?)
                } else {
                    if self.eat(&Token::Comma) {
                        let mut extra = Vec::new();
                        loop {
                            let decl_tree = self.parse_declarator_tree()?;
                            let attrs = self.consume_declaration_attributes()?;
                            let (name2, full_type2, decl_params2) =
                                Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                            let full_type2 =
                                Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                            let full_type2 =
                                self.apply_vector_size_attr(full_type2, attrs.vector_size);
                            let full_type2 = if base_type == CType::Struct {
                                if let Some(ref tag) = saved_struct_tag {
                                    Self::replace_scalar_struct(&full_type2, tag)
                                } else {
                                    full_type2
                                }
                            } else {
                                full_type2
                            };
                            let ctype2 = full_type2.to_ctype();
                            let pi2 = match &full_type2 {
                                FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                                _ => None,
                            };
                            if let Some(func_info2) = decl_params2 {
                                self.add_value_type(
                                    name2.clone(),
                                    Self::function_full_type(full_type2.clone(), &func_info2),
                                )?;
                                extra.push(BlockItem::Declaration(Declaration::FunDecl(
                                    FunctionDeclaration {
                                        name: name2,
                                        return_type: ctype2,
                                        return_ptr_info: pi2,
                                        return_full_type: Some(full_type2),
                                        params: func_info2.params,
                                        volatile_params: Vec::new(),
                                        body: None,
                                        storage_class: sc.clone(),
                                        param_full_types: func_info2.param_full_types,
                                        deprecated_params: func_info2.deprecated_params,
                                        variadic: func_info2.variadic,
                                        zero_fixed_variadic: func_info2.zero_fixed_variadic,
                                        old_style: func_info2.old_style,
                                        noreturn: decl_noreturn,
                                        no_instrument_function: decl_no_instrument,
                                        is_inline: spec_inline,
                                        gnu_inline: false,
                                    },
                                )));
                            } else {
                                let mut decl = self.make_var_decl(
                                    name2,
                                    &full_type2,
                                    ctype2,
                                    pi2,
                                    sc.clone(),
                                    decl_alignment.max(attrs.alignment),
                                )?;
                                decl.volatile = qualifiers & 2 != 0;
                                self.add_value_type(
                                    decl.name.clone(),
                                    self.var_decl_full_type(&decl)?,
                                )?;
                                extra.push(BlockItem::Declaration(Declaration::VarDecl(decl)));
                            }
                            if !self.eat(&Token::Comma) {
                                break;
                            }
                        }
                        self.expect_token(Token::Semicolon)?;
                        self.pending_block_items.extend(extra);
                    } else {
                        self.expect_token(Token::Semicolon)?;
                    }
                    None
                };

                Ok(BlockItem::Declaration(Declaration::FunDecl(
                    FunctionDeclaration {
                        name,
                        return_type: ctype,
                        return_ptr_info: pi,
                        return_full_type: Some(full_type.clone()),
                        params: func_info.params,
                        volatile_params,
                        body,
                        storage_class: sc,
                        param_full_types: func_info.param_full_types,
                        deprecated_params: func_info.deprecated_params,
                        variadic: func_info.variadic,
                        zero_fixed_variadic: func_info.zero_fixed_variadic,
                        old_style: func_info.old_style,
                        noreturn: decl_noreturn,
                        no_instrument_function: decl_no_instrument,
                        is_inline: spec_inline,
                        gnu_inline: false,
                    },
                )))
            } else {
                let mut first = self.make_var_decl(
                    name,
                    &full_type,
                    ctype,
                    pi,
                    binding(post_attrs.argument_register),
                    decl_alignment,
                )?;
                first.volatile = qualifiers & 2 != 0;
                self.add_value_type(first.name.clone(), self.var_decl_full_type(&first)?)?;
                self.remember_base_qualifiers(&first.name, qualifiers);
                // Check for multiple declarators: int x = 1, y, *z;
                if self.eat(&Token::Comma) {
                    let mut extra = Vec::new();
                    loop {
                        self.pending_cleanup.clone_from(&group_cleanup);
                        let decl_tree = self.parse_declarator_tree()?;
                        let attrs = self.consume_declaration_attributes()?;
                        let (name2, full_type2, decl_params2) =
                            Self::process_declarator(&decl_tree, base_type, td_ft.as_ref());
                        let full_type2 =
                            Self::apply_declarator_mode(full_type2, attrs.mode.as_deref());
                        let full_type2 = self.apply_vector_size_attr(full_type2, attrs.vector_size);
                        let full_type2 = if base_type == CType::Struct {
                            if let Some(ref tag) = saved_struct_tag {
                                Self::replace_scalar_struct(&full_type2, tag)
                            } else {
                                full_type2
                            }
                        } else {
                            full_type2
                        };
                        let ctype2 = full_type2.to_ctype();
                        let pi2 = match &full_type2 {
                            FullType::Pointer(inner) => Some(ptr_info_from_full(inner)),
                            _ => None,
                        };
                        if let Some(func_info2) = decl_params2 {
                            self.add_value_type(
                                name2.clone(),
                                Self::function_full_type(full_type2.clone(), &func_info2),
                            )?;
                            extra.push(BlockItem::Declaration(Declaration::FunDecl(
                                FunctionDeclaration {
                                    name: name2,
                                    return_type: ctype2,
                                    return_ptr_info: pi2,
                                    return_full_type: Some(full_type2),
                                    params: func_info2.params,
                                    volatile_params: Vec::new(),
                                    body: None,
                                    storage_class: sc.clone(),
                                    param_full_types: func_info2.param_full_types,
                                    deprecated_params: func_info2.deprecated_params,
                                    variadic: func_info2.variadic,
                                    zero_fixed_variadic: func_info2.zero_fixed_variadic,
                                    old_style: func_info2.old_style,
                                    noreturn: decl_noreturn,
                                    no_instrument_function: decl_no_instrument,
                                    is_inline: spec_inline,
                                    gnu_inline: false,
                                },
                            )));
                        } else {
                            let mut decl = self.make_var_decl(
                                name2,
                                &full_type2,
                                ctype2,
                                pi2,
                                binding(attrs.argument_register),
                                decl_alignment.max(attrs.alignment),
                            )?;
                            decl.volatile = qualifiers & 2 != 0;
                            self.add_value_type(
                                decl.name.clone(),
                                self.var_decl_full_type(&decl)?,
                            )?;
                            self.remember_base_qualifiers(&decl.name, qualifiers);
                            extra.push(BlockItem::Declaration(Declaration::VarDecl(decl)));
                        }
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect_token(Token::Semicolon)?;
                    // Stash extras for parse_block to collect
                    self.pending_block_items.extend(extra);
                } else {
                    self.expect_token(Token::Semicolon)?;
                }
                Ok(BlockItem::Declaration(Declaration::VarDecl(first)))
            }
        } else {
            Ok(BlockItem::Statement(self.parse_statement()?))
        }
    }

    // --------------------------------------------------------
    // Statements
    // --------------------------------------------------------

    /// Parse `asm [qualifiers] ( template [: outputs [: inputs [: clobbers
    /// [: labels]]]] ) ;` after the lexer's `AsmStatement` token.
    pub(super) fn parse_asm_statement(&mut self) -> ParseResult<Statement> {
        let Token::AsmStatement { goto, .. } = self.advance()? else {
            return Err(self.format_error("expected asm statement"));
        };
        self.expect_token(Token::OpenParen)?;
        let template = self.parse_asm_string()?;
        let mut asm = InlineAsmStatement {
            template,
            outputs: Vec::new(),
            inputs: Vec::new(),
            clobbers: Vec::new(),
            labels: Vec::new(),
            basic: true,
        };
        for section in 0..4 {
            if !self.eat(&Token::Colon) {
                break;
            }
            asm.basic = false;
            if self.at(&Token::Colon) || self.at(&Token::CloseParen) {
                continue;
            }
            loop {
                match section {
                    0 | 1 => {
                        let name = if self.eat(&Token::OpenBracket) {
                            let name = self.parse_identifier()?;
                            self.expect_token(Token::CloseBracket)?;
                            Some(name)
                        } else {
                            None
                        };
                        let constraint = self.parse_asm_string()?;
                        self.expect_token(Token::OpenParen)?;
                        let expr = self.parse_expression()?;
                        self.expect_token(Token::CloseParen)?;
                        let operand = AsmOperandSpec {
                            name,
                            constraint,
                            expr,
                        };
                        if section == 0 {
                            asm.outputs.push(operand);
                        } else {
                            asm.inputs.push(operand);
                        }
                    }
                    2 => asm.clobbers.push(self.parse_asm_string()?),
                    _ => asm.labels.push(self.parse_label_name()?),
                }
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect_token(Token::CloseParen)?;
        self.expect_token(Token::Semicolon)?;
        if goto == asm.labels.is_empty() {
            return Err(
                self.format_error("asm goto requires a nonempty label list and the goto qualifier")
            );
        }
        Ok(Statement::InlineAsm(Box::new(asm)))
    }

    /// Adjacent narrow string literals, concatenated.
    fn parse_asm_string(&mut self) -> ParseResult<String> {
        let mut text = String::new();
        let mut any = false;
        while let Some(Token::StringLiteral(_) | Token::StringLiteralWithWideForm(_, _)) =
            self.peek()
        {
            match self.advance()? {
                Token::StringLiteral(part) | Token::StringLiteralWithWideForm(part, _) => {
                    text.push_str(&part)
                }
                _ => unreachable!(),
            }
            any = true;
        }
        if !any {
            return Err(self.format_error("expected string literal in asm statement"));
        }
        Ok(text)
    }

    /// Parses a statement. Array bounds captured while doing so are evaluated
    /// right before it, so that a loop body recomputes them every time.
    pub(super) fn parse_statement(&mut self) -> ParseResult<Statement> {
        let enclosing = std::mem::take(&mut self.pending_pre_block_items);
        let statement = self.parse_unscoped_statement()?;
        let mut items = std::mem::replace(&mut self.pending_pre_block_items, enclosing);
        if items.is_empty() {
            return Ok(statement);
        }
        items.push(BlockItem::Statement(statement));
        Ok(Statement::Block(items))
    }

    fn parse_unscoped_statement(&mut self) -> ParseResult<Statement> {
        match self.peek() {
            Some(Token::AsmStatement { .. }) => self.parse_asm_statement(),
            Some(Token::KWReturn) => {
                self.advance()?;
                if self.at(&Token::Semicolon) {
                    self.advance()?;
                    Ok(Statement::Return(None))
                } else {
                    let exp = self.parse_expression()?;
                    self.expect_token(Token::Semicolon)?;
                    Ok(Statement::Return(Some(exp)))
                }
            }
            Some(Token::KWIf) => {
                self.advance()?;
                self.expect_token(Token::OpenParen)?;
                let condition = self.parse_expression()?;
                self.expect_token(Token::CloseParen)?;
                let then_stmt = Box::new(self.parse_statement()?);
                let else_stmt = if self.eat(&Token::KWElse) {
                    Some(Box::new(self.parse_statement()?))
                } else {
                    None
                };
                Ok(Statement::If(condition, then_stmt, else_stmt))
            }
            Some(Token::KWWhile) => {
                self.advance()?;
                self.expect_token(Token::OpenParen)?;
                let condition = self.parse_expression()?;
                self.expect_token(Token::CloseParen)?;
                let body = Box::new(self.parse_statement()?);
                Ok(Statement::While {
                    condition,
                    body,
                    label: String::new(), // filled by resolve pass
                })
            }
            Some(Token::KWDo) => {
                self.advance()?;
                let body = Box::new(self.parse_statement()?);
                self.expect_token(Token::KWWhile)?;
                self.expect_token(Token::OpenParen)?;
                let condition = self.parse_expression()?;
                self.expect_token(Token::CloseParen)?;
                self.expect_token(Token::Semicolon)?;
                Ok(Statement::DoWhile {
                    body,
                    condition,
                    label: String::new(),
                })
            }
            Some(Token::KWFor) => {
                self.advance()?;
                self.expect_token(Token::OpenParen)?;
                let mut hoisted_items: Vec<BlockItem> = Vec::new();
                let init = if self.is_declaration_start() {
                    // A declaration with several declarators (`for (int i = 0, j = n; ...)`)
                    // is hoisted into an enclosing block ahead of an init-less loop.
                    let first = self.parse_block_item()?;
                    hoisted_items.append(&mut self.pending_pre_block_items);
                    hoisted_items.push(first);
                    hoisted_items.append(&mut self.pending_block_items);
                    if let [BlockItem::Declaration(Declaration::VarDecl(_))] =
                        hoisted_items.as_slice()
                    {
                        let Some(BlockItem::Declaration(Declaration::VarDecl(vd))) =
                            hoisted_items.pop()
                        else {
                            unreachable!();
                        };
                        ForInit::Declaration(vd)
                    } else {
                        ForInit::Expression(None)
                    }
                } else if self.eat(&Token::Semicolon) {
                    ForInit::Expression(None)
                } else {
                    let exp = self.parse_expression()?;
                    self.expect_token(Token::Semicolon)?;
                    ForInit::Expression(Some(exp))
                };
                let condition = if self.at(&Token::Semicolon) {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.expect_token(Token::Semicolon)?;
                let post = if self.at(&Token::CloseParen) {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.expect_token(Token::CloseParen)?;
                let body = Box::new(self.parse_statement()?);
                let for_statement = Statement::For {
                    init: Box::new(init),
                    condition,
                    post,
                    body,
                    label: String::new(),
                };
                if hoisted_items.is_empty() {
                    Ok(for_statement)
                } else {
                    hoisted_items.push(BlockItem::Statement(for_statement));
                    Ok(Statement::Block(hoisted_items))
                }
            }
            Some(Token::KWBreak) => {
                self.advance()?;
                self.expect_token(Token::Semicolon)?;
                Ok(Statement::Break(String::new())) // filled by resolve pass
            }
            Some(Token::KWContinue) => {
                self.advance()?;
                self.expect_token(Token::Semicolon)?;
                Ok(Statement::Continue(String::new()))
            }
            Some(Token::KWGoto) => {
                self.advance()?;
                if self.eat(&Token::Star) {
                    let target = self.parse_expression()?;
                    self.expect_token(Token::Semicolon)?;
                    Ok(Statement::IndirectGoto(target))
                } else {
                    let label = self.parse_label_name()?;
                    self.expect_token(Token::Semicolon)?;
                    Ok(Statement::Goto(label))
                }
            }
            Some(Token::KWSwitch) => {
                self.advance()?;
                self.expect_token(Token::OpenParen)?;
                let control = self.parse_expression()?;
                self.expect_token(Token::CloseParen)?;
                let body = Box::new(self.parse_statement()?);
                Ok(Statement::Switch {
                    control,
                    body,
                    label: String::new(),
                    cases: Vec::new(),
                })
            }
            Some(Token::KWCase) => {
                self.advance()?;
                let value = self.parse_expression()?;
                let end_value = if self.eat(&Token::Ellipsis) {
                    Some(self.parse_expression()?)
                } else {
                    None
                };
                self.expect_token(Token::Colon)?;
                let body = if self.at(&Token::CloseBrace) {
                    Box::new(Statement::Null)
                } else {
                    Box::new(self.parse_statement()?)
                };
                Ok(Statement::Case {
                    value,
                    end_value,
                    body,
                    label: String::new(),
                })
            }
            Some(Token::KWDefault) => {
                self.advance()?;
                self.expect_token(Token::Colon)?;
                let body = if self.at(&Token::CloseBrace) {
                    Box::new(Statement::Null)
                } else {
                    Box::new(self.parse_statement()?)
                };
                Ok(Statement::Default {
                    body,
                    label: String::new(),
                })
            }
            Some(Token::OpenBrace) => Ok(Statement::Block(self.parse_block()?)),
            Some(Token::Semicolon) => {
                self.advance()?;
                Ok(Statement::Null)
            }
            Some(Token::Identifier(name)) if name == "__label__" => {
                self.advance()?;
                loop {
                    let name = self.parse_identifier()?;
                    let unique = format!("{name}.local.{}", self.pos);
                    let scope = self.local_labels.last_mut().unwrap();
                    if scope.insert(name.clone(), unique).is_some() {
                        return Err(self.format_error(&format!("duplicate local label '{name}'")));
                    }
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                self.expect_token(Token::Semicolon)?;
                Ok(Statement::Null)
            }
            // Check for labeled statement: identifier ':'
            Some(Token::Identifier(_))
                if self.pos + 1 < self.tokens.len()
                    && self.tokens[self.pos + 1] == Token::Colon =>
            {
                let name = self.parse_label_name()?;
                self.expect_token(Token::Colon)?;
                let stmt = if self.at(&Token::CloseBrace) {
                    Box::new(Statement::Null)
                } else {
                    Box::new(self.parse_statement()?)
                };
                Ok(Statement::Label(name, stmt))
            }
            _ => {
                let exp = self.parse_expression()?;
                self.expect_token(Token::Semicolon)?;
                Ok(Statement::Expression(exp))
            }
        }
    }

    // --------------------------------------------------------
    // Expressions (precedence climbing)
    // --------------------------------------------------------

    pub(super) fn parse_expression(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_assignment()?;
        while self.eat(&Token::Comma) {
            let right = self.parse_assignment()?;
            left = Exp::Comma(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_assignment(&mut self) -> ParseResult<Exp> {
        let left = self.parse_conditional()?;

        match self.peek().cloned() {
            Some(Token::Assign) => {
                self.advance()?;
                let right = self.parse_assignment()?; // right-associative
                Ok(Exp::Assign(Box::new(left), Box::new(right)))
            }
            Some(tok) => {
                if let Some(op) = Self::compound_assign_op(&tok) {
                    self.advance()?;
                    let right = self.parse_assignment()?;
                    Ok(Exp::CompoundAssign(op, Box::new(left), Box::new(right)))
                } else {
                    Ok(left)
                }
            }
            None => Ok(left),
        }
    }

    pub(super) fn compound_assign_op(tok: &Token) -> Option<BinaryOp> {
        match tok {
            Token::PlusAssign => Some(BinaryOp::Add),
            Token::MinusAssign => Some(BinaryOp::Sub),
            Token::StarAssign => Some(BinaryOp::Mul),
            Token::SlashAssign => Some(BinaryOp::Div),
            Token::PercentAssign => Some(BinaryOp::Mod),
            Token::AmpersandAssign => Some(BinaryOp::BitwiseAnd),
            Token::PipeAssign => Some(BinaryOp::BitwiseOr),
            Token::CaretAssign => Some(BinaryOp::BitwiseXor),
            Token::ShiftLeftAssign => Some(BinaryOp::ShiftLeft),
            Token::ShiftRightAssign => Some(BinaryOp::ShiftRight),
            _ => None,
        }
    }

    pub(super) fn parse_conditional(&mut self) -> ParseResult<Exp> {
        let cond = self.parse_logical_or()?;
        if self.eat(&Token::Question) {
            let then_exp = if self.at(&Token::Colon) {
                cond.clone()
            } else {
                self.parse_expression()?
            };
            self.expect_token(Token::Colon)?;
            let else_exp = self.parse_conditional()?; // right-associative
            Ok(Exp::Conditional(
                Box::new(cond),
                Box::new(then_exp),
                Box::new(else_exp),
            ))
        } else {
            Ok(cond)
        }
    }

    pub(super) fn parse_logical_or(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_logical_and()?;
        while self.eat(&Token::LogicalOr) {
            let right = self.parse_logical_and()?;
            left = Exp::Binary(BinaryOp::LogicalOr, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_logical_and(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_bitwise_or()?;
        while self.eat(&Token::LogicalAnd) {
            let right = self.parse_bitwise_or()?;
            left = Exp::Binary(BinaryOp::LogicalAnd, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_bitwise_or(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_bitwise_xor()?;
        while self.eat(&Token::Pipe) {
            let right = self.parse_bitwise_xor()?;
            left = Exp::Binary(BinaryOp::BitwiseOr, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_bitwise_xor(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_bitwise_and()?;
        while self.eat(&Token::Caret) {
            let right = self.parse_bitwise_and()?;
            left = Exp::Binary(BinaryOp::BitwiseXor, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_bitwise_and(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_equality()?;
        while self.eat(&Token::Ampersand) {
            let right = self.parse_equality()?;
            left = Exp::Binary(BinaryOp::BitwiseAnd, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn parse_equality(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_relational()?;
        loop {
            match self.peek().cloned() {
                Some(Token::EqualEqual) => {
                    self.advance()?;
                    let right = self.parse_relational()?;
                    left = Exp::Binary(BinaryOp::Equal, Box::new(left), Box::new(right));
                }
                Some(Token::NotEqual) => {
                    self.advance()?;
                    let right = self.parse_relational()?;
                    left = Exp::Binary(BinaryOp::NotEqual, Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    pub(super) fn parse_relational(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_shift()?;
        loop {
            match self.peek().cloned() {
                Some(Token::LessThan) => {
                    self.advance()?;
                    let right = self.parse_shift()?;
                    left = Exp::Binary(BinaryOp::LessThan, Box::new(left), Box::new(right));
                }
                Some(Token::GreaterThan) => {
                    self.advance()?;
                    let right = self.parse_shift()?;
                    left = Exp::Binary(BinaryOp::GreaterThan, Box::new(left), Box::new(right));
                }
                Some(Token::LessEqual) => {
                    self.advance()?;
                    let right = self.parse_shift()?;
                    left = Exp::Binary(BinaryOp::LessEqual, Box::new(left), Box::new(right));
                }
                Some(Token::GreaterEqual) => {
                    self.advance()?;
                    let right = self.parse_shift()?;
                    left = Exp::Binary(BinaryOp::GreaterEqual, Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    pub(super) fn parse_shift(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_additive()?;
        loop {
            match self.peek().cloned() {
                Some(Token::ShiftLeft) => {
                    self.advance()?;
                    let right = self.parse_additive()?;
                    left = Exp::Binary(BinaryOp::ShiftLeft, Box::new(left), Box::new(right));
                }
                Some(Token::ShiftRight) => {
                    self.advance()?;
                    let right = self.parse_additive()?;
                    left = Exp::Binary(BinaryOp::ShiftRight, Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    pub(super) fn parse_additive(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_multiplicative()?;
        loop {
            match self.peek().cloned() {
                Some(Token::Plus) => {
                    self.advance()?;
                    let right = self.parse_multiplicative()?;
                    left = Exp::Binary(BinaryOp::Add, Box::new(left), Box::new(right));
                }
                Some(Token::Minus) => {
                    self.advance()?;
                    let right = self.parse_multiplicative()?;
                    left = Exp::Binary(BinaryOp::Sub, Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    pub(super) fn parse_multiplicative(&mut self) -> ParseResult<Exp> {
        let mut left = self.parse_unary()?;
        loop {
            match self.peek().cloned() {
                Some(Token::Star) => {
                    self.advance()?;
                    let right = self.parse_unary()?;
                    left = Exp::Binary(BinaryOp::Mul, Box::new(left), Box::new(right));
                }
                Some(Token::Slash) => {
                    self.advance()?;
                    let right = self.parse_unary()?;
                    left = Exp::Binary(BinaryOp::Div, Box::new(left), Box::new(right));
                }
                Some(Token::Percent) => {
                    self.advance()?;
                    let right = self.parse_unary()?;
                    left = Exp::Binary(BinaryOp::Mod, Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    // A type name inside an expression can introduce VLA bounds. Keep them
    // separate from declarations scheduled before the enclosing statement.
    fn parse_expression_type_name(&mut self) -> ParseResult<(FullType, Vec<BlockItem>)> {
        let enclosing = std::mem::take(&mut self.pending_pre_block_items);
        let ty = self.parse_type_name_full();
        let bounds = std::mem::replace(&mut self.pending_pre_block_items, enclosing);
        Ok((ty?, bounds))
    }

    fn with_type_bounds(&self, bounds: Vec<BlockItem>, value: Exp) -> ParseResult<Exp> {
        if bounds.is_empty() {
            return Ok(value);
        }
        let ty = self.typeof_expression(&value)?;
        Ok(Exp::StatementExpr(bounds, Some(Box::new(value)), Some(ty)))
    }

    pub(super) fn parse_unary(&mut self) -> ParseResult<Exp> {
        match self.peek().cloned() {
            Some(Token::Plus) => {
                self.advance()?;
                let operand = self.parse_unary()?;
                // Unary + performs integer promotion even inside sizeof.
                if matches!(self.typeof_expression(&operand), Ok(FullType::Scalar(t)) if t.is_small_integer())
                {
                    Ok(Exp::Cast(CType::Int, None, Box::new(operand)))
                } else {
                    Ok(operand)
                }
            }
            Some(Token::Minus) => {
                self.advance()?;
                Ok(Exp::Unary(UnaryOp::Negate, Box::new(self.parse_unary()?)))
            }
            Some(Token::Tilde) => {
                self.advance()?;
                Ok(Exp::Unary(
                    UnaryOp::Complement,
                    Box::new(self.parse_unary()?),
                ))
            }
            Some(Token::Bang) => {
                self.advance()?;
                Ok(Exp::Unary(
                    UnaryOp::LogicalNot,
                    Box::new(self.parse_unary()?),
                ))
            }
            Some(Token::Increment) => {
                self.advance()?;
                Ok(Exp::Unary(
                    UnaryOp::PreIncrement,
                    Box::new(self.parse_unary()?),
                ))
            }
            Some(Token::Decrement) => {
                self.advance()?;
                Ok(Exp::Unary(
                    UnaryOp::PreDecrement,
                    Box::new(self.parse_unary()?),
                ))
            }
            Some(Token::Star) => {
                self.advance()?;
                Ok(Exp::Unary(UnaryOp::Deref, Box::new(self.parse_unary()?)))
            }
            Some(Token::Ampersand) => {
                self.advance()?;
                let operand = self.parse_unary()?;
                if let Some(array) = self.lookup_vla(&operand) {
                    // The variable already holds the array's address.
                    let pointer = FullType::Pointer(Box::new(array.clone()));
                    return Ok(Exp::Cast(CType::Pointer, Some(pointer), Box::new(operand)));
                }
                Ok(Exp::Unary(UnaryOp::AddrOf, Box::new(operand)))
            }
            Some(Token::Identifier(name))
                if matches!(name.as_str(), "__real__" | "__imag__" | "__real" | "__imag") =>
            {
                let op = if matches!(name.as_str(), "__real__" | "__real") {
                    UnaryOp::RealPart
                } else {
                    UnaryOp::ImagPart
                };
                self.advance()?;
                Ok(Exp::Unary(op, Box::new(self.parse_unary()?)))
            }
            // sizeof expression or sizeof(type)
            Some(Token::KWSizeOf) => {
                self.advance()?;
                // sizeof(type) — check for ( followed by type keyword
                if self.at(&Token::OpenParen)
                    && self.pos + 1 < self.tokens.len()
                    && self.is_type_keyword(&self.tokens[self.pos + 1])
                {
                    self.advance()?;
                    let (full_type, bounds) = self.parse_expression_type_name()?;
                    self.expect_token(Token::CloseParen)?;
                    if let Some(size) = full_type.runtime_size(&self.struct_defs) {
                        return self.with_type_bounds(bounds, size);
                    }
                    // Bounds that cannot affect the size (e.g. pointer to
                    // VLA) may be left unevaluated.
                    if self.at(&Token::OpenBrace) {
                        let init = self.parse_array_init()?;
                        let full_type = self.infer_unsized_array_type(full_type, Some(&init))?;
                        let ctype = full_type.to_ctype();
                        return Ok(Exp::SizeOfType(ctype, full_type));
                    }
                    let ctype = full_type.to_ctype();
                    Ok(Exp::SizeOfType(ctype, full_type))
                } else {
                    // sizeof <unary-exp> (not a cast expression)
                    let operand = self.parse_unary()?;
                    let size = self
                        .lookup_vla(&operand)
                        .and_then(|array| array.runtime_size(&self.struct_defs));
                    if let Some(size) = size {
                        return Ok(size);
                    }
                    Ok(Exp::SizeOf(Box::new(operand)))
                }
            }
            Some(Token::KWAlignOf) => {
                self.advance()?;
                if self.at(&Token::OpenParen)
                    && self.pos + 1 < self.tokens.len()
                    && self.is_type_keyword(&self.tokens[self.pos + 1])
                {
                    self.advance()?;
                    let enclosing = std::mem::take(&mut self.pending_pre_block_items);
                    let parsed = self.parse_aligned_type_name();
                    self.pending_pre_block_items = enclosing;
                    let (full_type, alignment) = parsed?;
                    self.expect_token(Token::CloseParen)?;
                    Ok(match alignment {
                        Some(alignment) => Exp::ULongConstant(alignment.get() as i64),
                        None => Exp::AlignOfType(full_type),
                    })
                } else {
                    let operand = self.parse_unary()?;
                    if let Exp::Var(name) = &operand {
                        if let Some(alignment) = self.declared_alignment(name) {
                            let alignment = i64::try_from(alignment).map_err(|_| {
                                self.format_error("function alignment exceeds i64 range")
                            })?;
                            return Ok(Exp::Constant(alignment));
                        }
                    }
                    let full_type = self.typeof_expression(&operand)?;
                    Ok(Exp::AlignOfType(full_type))
                }
            }
            // Cast expression or compound literal: (type) unary or (type){init}
            Some(Token::OpenParen)
                if self.pos + 1 < self.tokens.len()
                    && self.is_type_keyword(&self.tokens[self.pos + 1]) =>
            {
                self.advance()?; // consume '('
                let (full_type, bounds) = self.parse_expression_type_name()?;
                self.expect_token(Token::CloseParen)?;
                if self.at(&Token::OpenBrace) {
                    // Compound literal: (Type){init}
                    let init = self.parse_array_init()?;
                    let full_type = self.infer_unsized_array_type(full_type, Some(&init))?;
                    // Treat as a cast of the initializer to the target type
                    let target_type = full_type.to_ctype();
                    self.parse_postfix_suffix(Exp::Cast(
                        target_type,
                        Some(full_type),
                        Box::new(init),
                    ))
                } else {
                    let target_type = full_type.to_ctype();
                    let operand = self.parse_unary()?;
                    let cast_ft = if target_type == CType::Pointer
                        || target_type == CType::Struct
                        || full_type.is_vector()
                    {
                        Some(full_type)
                    } else {
                        None
                    };
                    self.with_type_bounds(
                        bounds,
                        Exp::Cast(target_type, cast_ft, Box::new(operand)),
                    )
                }
            }
            _ => self.parse_postfix(),
        }
    }

    pub(super) fn parse_postfix(&mut self) -> ParseResult<Exp> {
        let expr = self.parse_primary()?;
        self.parse_postfix_suffix(expr)
    }

    pub(super) fn parse_postfix_suffix(&mut self, mut expr: Exp) -> ParseResult<Exp> {
        loop {
            match self.peek().cloned() {
                Some(Token::Increment) => {
                    self.advance()?;
                    expr = Exp::Unary(UnaryOp::PostIncrement, Box::new(expr));
                }
                Some(Token::Decrement) => {
                    self.advance()?;
                    expr = Exp::Unary(UnaryOp::PostDecrement, Box::new(expr));
                }
                Some(Token::OpenBracket) => {
                    self.advance()?;
                    let index = self.parse_expression()?;
                    self.expect_token(Token::CloseBracket)?;
                    expr = Exp::Subscript(Box::new(expr), Box::new(index));
                }
                Some(Token::Dot) => {
                    self.advance()?;
                    let member = self.parse_identifier()?;
                    expr = Exp::Dot(Box::new(expr), member);
                }
                Some(Token::Arrow) => {
                    self.advance()?;
                    let member = self.parse_identifier()?;
                    expr = Exp::Arrow(Box::new(expr), member);
                }
                Some(Token::OpenParen) => {
                    // Indirect call through expression: expr(args)
                    // e.g., ops[0](1,2) or get_func()(args)
                    self.advance()?;
                    let args = self.parse_arg_list()?;
                    self.expect_token(Token::CloseParen)?;
                    expr = match expr {
                        Exp::Var(name) => Exp::FunctionCall(name, args),
                        other => Exp::IndirectCall(Box::new(other), args),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    pub(super) fn generic_types_match(control: &FullType, association: &FullType) -> bool {
        let control = control.decay();
        let association = association.decay();
        control == association
            || matches!(
                (&control, &association),
                (FullType::Scalar(left), FullType::Scalar(right)) if left == right
            )
    }

    pub(super) fn parse_generic_selection(&mut self) -> ParseResult<Exp> {
        self.expect_token(Token::KWGeneric)?;
        self.expect_token(Token::OpenParen)?;
        let control_type = if self.is_type_keyword_at_pos() {
            self.parse_type_name_full()?
        } else {
            let control = self.parse_assignment()?;
            self.typeof_expression(&control)?
        };
        self.expect_token(Token::Comma)?;

        let mut selected = None;
        let mut default = None;
        loop {
            if self.eat(&Token::KWDefault) {
                if default.is_some() {
                    return Err(self.format_error("duplicate default generic association"));
                }
                self.expect_token(Token::Colon)?;
                let expr = self.parse_assignment()?;
                default = Some(expr);
            } else {
                let assoc_type = self.parse_type_name_full()?;
                self.expect_token(Token::Colon)?;
                let expr = self.parse_assignment()?;
                if selected.is_none() && Self::generic_types_match(&control_type, &assoc_type) {
                    selected = Some(expr);
                }
            }

            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect_token(Token::CloseParen)?;
        selected
            .or(default)
            .ok_or_else(|| self.format_error("no matching generic association"))
    }

    fn floating_constant(&self, literal: Token) -> ParseResult<Exp> {
        Ok(match literal {
            Token::FloatLiteral(value) => {
                Exp::Cast(CType::Float, None, Box::new(Exp::DoubleConstant(value)))
            }
            Token::LongDoubleLiteral(spelling) => {
                Exp::LongDoubleConstant(LongDouble::parse(&spelling, self.target)?)
            }
            Token::DoubleLiteral(value) => Exp::DoubleConstant(value),
            _ => return Err("expected a floating constant".to_string()),
        })
    }

    pub(super) fn parse_primary(&mut self) -> ParseResult<Exp> {
        // (name)(args) is an ordinary call that avoids macro expansion.
        // Keep tokens and source locations aligned, even on a replay.
        let (token, identifier_len) = match self.tokens.get(self.pos..) {
            Some(
                [Token::OpenParen, Token::Identifier(name), Token::CloseParen, Token::OpenParen, ..],
            ) if !self.is_typedef_name(name) => (Some(Token::Identifier(name.clone())), 3),
            _ => (self.peek().cloned(), 1),
        };
        match token {
            Some(Token::LogicalAnd) => {
                self.advance()?;
                let label = self.parse_label_name()?;
                Ok(Exp::LabelAddress(label))
            }
            Some(Token::KWGeneric) => {
                let selected = self.parse_generic_selection()?;
                // `_Generic(x, A: f, default: g)(args)` calls the selected
                // function (Tcl's Tcl_CreateObjCommand dispatch).
                if let (Exp::Var(name), true) = (&selected, self.at(&Token::OpenParen)) {
                    let name = name.clone();
                    self.advance()?;
                    let args = self.parse_arg_list()?;
                    self.expect_token(Token::CloseParen)?;
                    return Ok(Exp::FunctionCall(name, args));
                }
                Ok(selected)
            }
            Some(Token::IntLiteral(val)) => {
                self.advance()?;
                if val >= i32::MIN as i64 && val <= i32::MAX as i64 {
                    Ok(Exp::Constant(val))
                } else {
                    Ok(Exp::LongConstant(val))
                }
            }
            Some(Token::LongLiteral(val)) => {
                self.advance()?;
                Ok(Exp::LongConstant(val))
            }
            Some(Token::Int128Literal(val)) => {
                self.advance()?;
                Ok(Exp::Int128Constant(val))
            }
            Some(Token::UIntLiteral(val)) => {
                self.advance()?;
                // UInt constants > UINT_MAX are promoted to ulong
                if val > u32::MAX as i64 {
                    Ok(Exp::ULongConstant(val))
                } else {
                    Ok(Exp::UIntConstant(val))
                }
            }
            Some(Token::ULongLiteral(val)) => {
                self.advance()?;
                Ok(Exp::ULongConstant(val))
            }
            Some(Token::UInt128Literal(val)) => {
                self.advance()?;
                Ok(Exp::UInt128Constant(val))
            }
            Some(Token::DoubleLiteral(val)) => {
                self.advance()?;
                Ok(Exp::DoubleConstant(val))
            }
            Some(Token::FloatLiteral(val)) => {
                self.advance()?;
                Ok(Exp::Cast(
                    CType::Float,
                    None,
                    Box::new(Exp::DoubleConstant(val)),
                ))
            }
            Some(Token::LongDoubleLiteral(val)) => {
                self.advance()?;
                Ok(Exp::LongDoubleConstant(LongDouble::parse(
                    &val,
                    self.target,
                )?))
            }
            Some(Token::ImaginaryIntLiteral(val)) => {
                self.advance()?;
                Ok(Exp::ImaginaryIntConstant(val))
            }
            Some(Token::ImaginaryLiteral(literal)) => {
                self.advance()?;
                Ok(Exp::ImaginaryConstant(Box::new(
                    self.floating_constant(*literal)?,
                )))
            }
            Some(
                token @ (Token::CharLiteral(_)
                | Token::HighByteCharLiteral(_)
                | Token::WideCharLiteral(_)
                | Token::Utf8CharLiteral(_)
                | Token::Utf16CharLiteral(_)
                | Token::Utf32CharLiteral(_)),
            ) => {
                let exp = self
                    .character_literal_exp(&token)
                    .expect("character literal token");
                self.advance()?;
                Ok(exp)
            }
            Some(
                Token::StringLiteral(_)
                | Token::StringLiteralWithWideForm(_, _)
                | Token::WideStringLiteral(_)
                | Token::Utf16StringLiteral(_)
                | Token::Utf32StringLiteral(_),
            ) => {
                // Concatenate adjacent string literals. Narrow pieces can join
                // any prefixed literal; distinct non-narrow prefixes cannot.
                let mut parts: Vec<(String, String)> = Vec::new();
                let mut kind: Option<&'static str> = None;
                while matches!(
                    self.peek(),
                    Some(
                        Token::StringLiteral(_)
                            | Token::StringLiteralWithWideForm(_, _)
                            | Token::WideStringLiteral(_)
                            | Token::Utf16StringLiteral(_)
                            | Token::Utf32StringLiteral(_)
                    )
                ) {
                    match self.peek().cloned() {
                        Some(Token::StringLiteral(part)) => {
                            self.advance()?;
                            parts.push((part.clone(), part));
                        }
                        Some(Token::StringLiteralWithWideForm(part, wide)) => {
                            self.advance()?;
                            parts.push((part, wide));
                        }
                        Some(Token::WideStringLiteral(part)) => {
                            self.advance()?;
                            if let Some(existing) = kind {
                                if existing != "wide" {
                                    return Err(self.format_error(
                                        "cannot concatenate differently-prefixed string literals",
                                    ));
                                }
                            }
                            kind = Some("wide");
                            parts.push((part.clone(), part));
                        }
                        Some(Token::Utf16StringLiteral(part)) => {
                            self.advance()?;
                            if let Some(existing) = kind {
                                if existing != "utf16" {
                                    return Err(self.format_error(
                                        "cannot concatenate differently-prefixed string literals",
                                    ));
                                }
                            }
                            kind = Some("utf16");
                            parts.push((part.clone(), part));
                        }
                        Some(Token::Utf32StringLiteral(part)) => {
                            self.advance()?;
                            if let Some(existing) = kind {
                                if existing != "utf32" {
                                    return Err(self.format_error(
                                        "cannot concatenate differently-prefixed string literals",
                                    ));
                                }
                            }
                            kind = Some("utf32");
                            parts.push((part.clone(), part));
                        }
                        _ => {
                            return Err(self.format_error("unexpected string literal state"));
                        }
                    }
                }
                let s: String = parts
                    .into_iter()
                    .map(|(narrow, wide)| if kind.is_some() { wide } else { narrow })
                    .collect();
                match kind {
                    Some("wide") => Ok(Exp::WideStringLiteral(s)),
                    Some("utf16") => Ok(Exp::Utf16StringLiteral(s)),
                    Some("utf32") => Ok(Exp::Utf32StringLiteral(s)),
                    Some(_) => Err(self.format_error("unexpected string literal prefix state")),
                    None => Ok(Exp::StringLiteral(s)),
                }
            }
            Some(Token::Identifier(name)) => {
                self.pos += identifier_len;
                if matches!(
                    name.as_str(),
                    "__FUNCTION__" | "__PRETTY_FUNCTION__" | "__func__"
                ) {
                    let name = self.current_function_name.as_deref().unwrap_or_default();
                    return Ok(Exp::StringLiteral(
                        name.as_bytes().iter().copied().map(char::from).collect(),
                    ));
                }
                // Check for function call
                if self.eat(&Token::OpenParen) {
                    if name == "__builtin_types_compatible_p" {
                        let left_start = self.pos;
                        let left = self.parse_type_name_full()?;
                        let left_tokens = self.tokens[left_start..self.pos].to_vec();
                        self.expect_token(Token::Comma)?;
                        let right_start = self.pos;
                        let right = self.parse_type_name_full()?;
                        let right_tokens = self.tokens[right_start..self.pos].to_vec();
                        self.expect_token(Token::CloseParen)?;
                        let compatible = Self::gnu_types_compatible(&left, &right)
                            && Self::gnu_type_meta_compatible(
                                &self.compat_type_meta(&left, &left_tokens),
                                &self.compat_type_meta(&right, &right_tokens),
                            );
                        return Ok(Exp::Constant(compatible as i64));
                    }
                    if name == "__builtin_available" {
                        // Clang's `__builtin_available(macOS 15.4, iOS 18.4, *)`.
                        // rnqcc compiles for the host it runs on, so treat the
                        // listed platform versions as available.
                        let mut depth = 0usize;
                        loop {
                            match self.advance()? {
                                Token::OpenParen => depth += 1,
                                Token::CloseParen if depth == 0 => break,
                                Token::CloseParen => depth -= 1,
                                _ => {}
                            }
                        }
                        return Ok(Exp::Constant(1));
                    }
                    if name == "__builtin_offsetof" {
                        let full_type = self.parse_type_name_full()?;
                        self.expect_token(Token::Comma)?;
                        let offset = self.offsetof_member_designator(full_type)?;
                        self.expect_token(Token::CloseParen)?;
                        return Ok(offset);
                    }
                    if name == "__builtin_va_arg" {
                        let ap = self.parse_assignment()?;
                        self.expect_token(Token::Comma)?;
                        let full_type = self.parse_type_name_full()?;
                        if full_type == FullType::Scalar(CType::Void) {
                            return Err(
                                self.format_error("__builtin_va_arg cannot read a void value")
                            );
                        }
                        self.expect_token(Token::CloseParen)?;
                        return Ok(Exp::VaArg(Box::new(ap), full_type));
                    }
                    let args = self.parse_arg_list()?;
                    self.expect_token(Token::CloseParen)?;
                    if name == "__builtin_expect" || name == "__builtin_expect_with_probability" {
                        let expected_args = if name == "__builtin_expect" { 2 } else { 3 };
                        if args.len() != expected_args {
                            return Err(self.format_error(&format!(
                                "{} requires exactly {} arguments",
                                name, expected_args
                            )));
                        }
                        let mut args = args;
                        let value = args.drain(..1).next().ok_or_else(|| {
                            self.format_error(&format!("{} requires an argument", name))
                        })?;
                        return Ok(Exp::BuiltinExpect(Box::new(value), args));
                    }
                    // Optimizer hint; the argument is never evaluated.
                    if name == "__builtin_assume" {
                        if args.len() != 1 {
                            return Err(
                                self.format_error("__builtin_assume requires exactly one argument")
                            );
                        }
                        return Ok(Exp::Cast(CType::Void, None, Box::new(Exp::Constant(0))));
                    }
                    // Endian conversion macros occur in switch cases and enums.
                    if let [arg] = args.as_slice() {
                        let ty = match name.as_str() {
                            "__builtin_bswap16" => Some(CType::UShort),
                            "__builtin_bswap32" => Some(CType::UInt),
                            "__builtin_bswap64" => Some(CType::ULong),
                            _ => None,
                        };
                        if let Some(ty) = ty {
                            if let Some(n) = self.eval_integer_constant_exp_with_layout(arg) {
                                return Ok(match ty {
                                    CType::UShort => Exp::Cast(
                                        ty,
                                        None,
                                        Box::new(Exp::Constant((n as u16).swap_bytes().into())),
                                    ),
                                    CType::UInt => {
                                        Exp::UIntConstant((n as u32).swap_bytes().into())
                                    }
                                    _ => Exp::ULongConstant(n.swap_bytes()),
                                });
                            }
                        }
                    }
                    // Array bounds, case labels and bit-field widths must
                    // see the same target-width count as runtime calls.
                    if let [arg] = args.as_slice() {
                        if let Some((kind, width)) = crate::bit_builtin::BitBuiltinKind::parse(
                            &name,
                            self.target.arch.is_ilp32(),
                        ) {
                            if let Some(result) = self
                                .eval_integer_constant_exp_with_layout(arg)
                                .and_then(|n| kind.evaluate(width, n))
                            {
                                return Ok(Exp::Constant(result));
                            }
                        }
                    }
                    if name == "__builtin_constant_p" {
                        if args.len() > 1 {
                            return Err(self.format_error(
                                "__builtin_constant_p requires exactly one argument",
                            ));
                        }
                        let Some(arg) = args.first() else {
                            return Err(
                                self.format_error("__builtin_constant_p requires an argument")
                            );
                        };
                        let is_constant = self.builtin_known_integer(arg).is_some()
                            || matches!(
                                arg,
                                Exp::DoubleConstant(_)
                                    | Exp::LongDoubleConstant(_)
                                    | Exp::StringLiteral(_)
                            );
                        if !is_constant
                            && self.optimization_facts.is_some()
                            && self.current_function_name.is_some()
                        {
                            // Retain side-effect-free queries for local propagation and
                            // specialization of inline wrappers. Never evaluate the operand.
                            match arg {
                                Exp::Var(_) => return Ok(Exp::FunctionCall(name, args)),
                                Exp::Binary(BinaryOp::Add | BinaryOp::Sub, a, b)
                                    if matches!(a.as_ref(), Exp::Var(_))
                                        && matches!(b.as_ref(), Exp::Constant(_)) =>
                                {
                                    return Ok(Exp::FunctionCall(name, args))
                                }
                                Exp::Subscript(base, index) => {
                                    if let (Exp::StringLiteral(text), Exp::Constant(i)) =
                                        (base.as_ref(), index.as_ref())
                                    {
                                        return Ok(Exp::Constant(i64::from(
                                            *i >= 0 && *i as usize <= c_string_byte_len(text),
                                        )));
                                    }
                                }
                                _ => {}
                            }
                        }
                        return Ok(Exp::Constant(is_constant as i64));
                    }
                    if name == "__builtin_classify_type" {
                        if args.len() > 1 {
                            return Err(self.format_error(
                                "__builtin_classify_type requires exactly one argument",
                            ));
                        }
                        let Some(arg) = args.first() else {
                            return Err(
                                self.format_error("__builtin_classify_type requires an argument")
                            );
                        };
                        let ty = self.typeof_expression(arg)?.to_ctype();
                        return Ok(Exp::Constant(if ty.is_floating() { 8 } else { 1 }));
                    }
                    if name == "__builtin_signbit" {
                        if args.len() > 1 {
                            return Err(self
                                .format_error("__builtin_signbit requires exactly one argument"));
                        }
                        if args.is_empty() {
                            return Err(self.format_error("__builtin_signbit requires an argument"));
                        }
                        return Ok(Exp::FunctionCall(name, args));
                    }
                    if name == "__builtin_strlen" {
                        if args.len() > 1 {
                            return Err(
                                self.format_error("__builtin_strlen requires exactly one argument")
                            );
                        }
                        let Some(arg) = args.first() else {
                            return Err(self.format_error("__builtin_strlen requires an argument"));
                        };
                        if let Exp::StringLiteral(s) = arg {
                            let length = i64::try_from(c_string_byte_len(s)).map_err(|_| {
                                self.format_error("__builtin_strlen result exceeds i64 range")
                            })?;
                            return Ok(Exp::ULongConstant(length));
                        }
                    }
                    let (name, args) = Self::c11_atomic_to_gnu(name, args);
                    if let Some(comparison) = Self::floating_comparison_builtin(&name, &args) {
                        return comparison;
                    }
                    if let Some(fallback) = Self::fortified_builtin_fallback(&name, &args) {
                        return fallback.map_err(|err| self.format_error(&err));
                    }
                    if matches!(
                        name.as_str(),
                        "__builtin_object_size" | "__builtin_dynamic_object_size"
                    ) {
                        if args.len() != 2 {
                            return Err(self.format_error(&format!(
                                "{} requires exactly two arguments",
                                name
                            )));
                        }
                        let mode = self
                            .eval_integer_constant_exp_with_layout(&args[1])
                            .ok_or_else(|| {
                                self.format_error(&format!(
                                    "{} mode argument must be an integer constant",
                                    name
                                ))
                            })?;
                        if !(0..=3).contains(&mode) {
                            return Err(self
                                .format_error(&format!("{} mode must be between 0 and 3", name)));
                        }
                        return Ok(if mode >= 2 {
                            Exp::ULongConstant(0)
                        } else {
                            Exp::ULongConstant(-1)
                        });
                    }
                    if name == "__builtin_assume_aligned" {
                        if !(2..=3).contains(&args.len()) {
                            return Err(self.format_error(
                                "__builtin_assume_aligned requires two or three arguments",
                            ));
                        }
                        let value = args[0].clone();
                        let mut result = value;
                        for arg in args[1..].iter().rev() {
                            result = Exp::Comma(Box::new(arg.clone()), Box::new(result));
                        }
                        return Ok(result);
                    }
                    if name == "__builtin_prefetch" {
                        if !(1..=3).contains(&args.len()) {
                            return Err(self.format_error(
                                "__builtin_prefetch requires one to three arguments",
                            ));
                        }
                        let result = args.into_iter().fold(Exp::Constant(0), |result, arg| {
                            Exp::Comma(Box::new(arg), Box::new(result))
                        });
                        return Ok(result);
                    }
                    if name == "__builtin_va_end" {
                        if args.len() != 1 {
                            return Err(
                                self.format_error("__builtin_va_end requires exactly one argument")
                            );
                        }
                        let arg = args.into_iter().next().ok_or_else(|| {
                            self.format_error("__builtin_va_end requires exactly one argument")
                        })?;
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Exp::Comma(Box::new(arg), Box::new(Exp::Constant(0)))),
                        ));
                    }
                    if matches!(
                        name.as_str(),
                        "__atomic_thread_fence" | "__atomic_signal_fence"
                    ) {
                        if args.len() != 1 {
                            return Err(self
                                .format_error(&format!("{} requires exactly one argument", name)));
                        }
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(&args, Exp::AtomicFence)),
                        ));
                    }
                    if name == "__sync_synchronize" {
                        if !args.is_empty() {
                            return Err(
                                self.format_error("__sync_synchronize requires no arguments")
                            );
                        }
                        return Ok(Exp::Cast(CType::Void, None, Box::new(Exp::AtomicFence)));
                    }
                    if let Some((bits, left)) = match name.as_str() {
                        "__builtin_rotateleft8" => Some((8, true)),
                        "__builtin_rotateleft16" => Some((16, true)),
                        "__builtin_rotateleft32" => Some((32, true)),
                        "__builtin_rotateleft64" => Some((64, true)),
                        "__builtin_rotateright8" => Some((8, false)),
                        "__builtin_rotateright16" => Some((16, false)),
                        "__builtin_rotateright32" => Some((32, false)),
                        "__builtin_rotateright64" => Some((64, false)),
                        _ => None,
                    } {
                        if args.len() != 2 {
                            return Err(self
                                .format_error(&format!("{name} requires exactly two arguments")));
                        }
                        return Ok(Self::rotate_exp(
                            args[0].clone(),
                            args[1].clone(),
                            bits,
                            left,
                        ));
                    }
                    if name == "__builtin_bswap32" {
                        if args.len() > 1 {
                            return Err(self
                                .format_error("__builtin_bswap32 requires exactly one argument"));
                        }
                        let Some(arg) = args.first() else {
                            return Err(self.format_error("__builtin_bswap32 requires an argument"));
                        };
                        return Ok(Self::bswap_exp(arg.clone(), 32));
                    }
                    if name == "__builtin_bswap64" {
                        if args.len() > 1 {
                            return Err(self
                                .format_error("__builtin_bswap64 requires exactly one argument"));
                        }
                        let Some(arg) = args.first() else {
                            return Err(self.format_error("__builtin_bswap64 requires an argument"));
                        };
                        return Ok(Self::bswap_exp(arg.clone(), 64));
                    }
                    if name == "__builtin_convertvector" && args.len() == 2 {
                        if let Exp::Var(type_name) = &args[1] {
                            if let Some(info) = self.lookup_visible_typedef(type_name) {
                                let target_ft = info.full_type.clone();
                                return Ok(Exp::Cast(
                                    target_ft.to_ctype(),
                                    Some(target_ft),
                                    Box::new(args[0].clone()),
                                ));
                            }
                        }
                    }
                    let generic_atomic_arity = match name.as_str() {
                        "__atomic_load" | "__atomic_store" => Some(3),
                        "__atomic_exchange" => Some(4),
                        "__atomic_compare_exchange" => Some(6),
                        _ => None,
                    };
                    if let Some(expected) = generic_atomic_arity {
                        if args.len() != expected {
                            return Err(
                                self.format_error(&format!("{name} requires {expected} arguments"))
                            );
                        }
                    }
                    if name == "__atomic_load_n" && args.len() == 2 {
                        return Ok(Self::atomic_after_args(
                            &args[1..],
                            Self::ordered_atomic_builtin_exp(Exp::Unary(
                                UnaryOp::Deref,
                                Box::new(args[0].clone()),
                            )),
                        ));
                    }
                    if name == "__atomic_load" && args.len() == 3 {
                        let ty = self.atomic_pointee_expression_type(&args[0])?;
                        if !matches!(ty, FullType::Scalar(_) | FullType::Pointer(_))
                            || ty.byte_size_with(&self.struct_defs) > 8
                        {
                            return Err(self.format_error(
                                "__atomic_load currently supports scalar objects up to 8 bytes",
                            ));
                        }
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(
                                &args[2..],
                                Self::ordered_atomic_builtin_exp(Exp::Assign(
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[1].clone()))),
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[0].clone()))),
                                )),
                            )),
                        ));
                    }
                    if name == "__atomic_store_n" && args.len() == 3 {
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(
                                &args[2..],
                                Self::ordered_atomic_builtin_exp(Exp::Assign(
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[0].clone()))),
                                    Box::new(args[1].clone()),
                                )),
                            )),
                        ));
                    }
                    if name == "__atomic_store" && args.len() == 3 {
                        let ty = self.atomic_pointee_expression_type(&args[0])?;
                        if !matches!(ty, FullType::Scalar(_) | FullType::Pointer(_))
                            || ty.byte_size_with(&self.struct_defs) > 8
                        {
                            return Err(self.format_error(
                                "__atomic_store currently supports scalar objects up to 8 bytes",
                            ));
                        }
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(
                                &args[2..],
                                Self::ordered_atomic_builtin_exp(Exp::Assign(
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[0].clone()))),
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[1].clone()))),
                                )),
                            )),
                        ));
                    }
                    if name == "__atomic_exchange" && args.len() == 4 {
                        let ty = self.atomic_pointee_expression_type(&args[0])?;
                        if !matches!(ty, FullType::Scalar(_) | FullType::Pointer(_))
                            || ty.to_ctype().is_floating()
                            || ty.byte_size_with(&self.struct_defs) > 8
                        {
                            return Err(self.format_error(
                                "__atomic_exchange currently supports integer and pointer objects up to 8 bytes",
                            ));
                        }
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(
                                &args[3..],
                                Exp::Assign(
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[2].clone()))),
                                    Box::new(Exp::AtomicExchange {
                                        ptr: Box::new(args[0].clone()),
                                        value: Box::new(Exp::Unary(
                                            UnaryOp::Deref,
                                            Box::new(args[1].clone()),
                                        )),
                                    }),
                                ),
                            )),
                        ));
                    }
                    if name == "__atomic_exchange_n" && args.len() == 3 {
                        return Ok(Self::atomic_after_args(
                            &args[2..],
                            Exp::AtomicExchange {
                                ptr: Box::new(args[0].clone()),
                                value: Box::new(args[1].clone()),
                            },
                        ));
                    }
                    if name == "__sync_lock_test_and_set" && args.len() >= 2 {
                        return Ok(Self::atomic_after_args(
                            &args[2..],
                            Exp::AtomicExchange {
                                ptr: Box::new(args[0].clone()),
                                value: Box::new(args[1].clone()),
                            },
                        ));
                    }
                    if name == "__sync_lock_release" && !args.is_empty() {
                        return Ok(Exp::Cast(
                            CType::Void,
                            None,
                            Box::new(Self::atomic_after_args(
                                &args[1..],
                                Self::ordered_atomic_builtin_exp(Exp::Assign(
                                    Box::new(Exp::Unary(UnaryOp::Deref, Box::new(args[0].clone()))),
                                    Box::new(Exp::Constant(0)),
                                )),
                            )),
                        ));
                    }
                    if name == "__atomic_compare_exchange_n" && args.len() == 6 {
                        return Ok(Self::atomic_after_args(
                            &args[3..],
                            Exp::AtomicCompareExchange {
                                ptr: Box::new(args[0].clone()),
                                expected: Box::new(args[1].clone()),
                                desired: Box::new(args[2].clone()),
                            },
                        ));
                    }
                    if name == "__atomic_compare_exchange" && args.len() == 6 {
                        let ty = self.atomic_pointee_expression_type(&args[0])?;
                        if !matches!(ty, FullType::Scalar(_) | FullType::Pointer(_))
                            || ty.to_ctype().is_floating()
                            || ty.byte_size_with(&self.struct_defs) > 8
                        {
                            return Err(self.format_error(
                                "__atomic_compare_exchange currently supports integer and pointer objects up to 8 bytes",
                            ));
                        }
                        return Ok(Self::atomic_after_args(
                            &args[3..],
                            Exp::AtomicCompareExchange {
                                ptr: Box::new(args[0].clone()),
                                expected: Box::new(args[1].clone()),
                                desired: Box::new(Exp::Unary(
                                    UnaryOp::Deref,
                                    Box::new(args[2].clone()),
                                )),
                            },
                        ));
                    }
                    if matches!(
                        name.as_str(),
                        "__sync_bool_compare_and_swap" | "__sync_val_compare_and_swap"
                    ) && args.len() == 3
                    {
                        return Ok(Exp::AtomicCompareSwap {
                            ptr: Box::new(args[0].clone()),
                            expected: Box::new(args[1].clone()),
                            desired: Box::new(args[2].clone()),
                            return_old: name == "__sync_val_compare_and_swap",
                        });
                    }
                    if let Some(op) = Self::atomic_fetch_op(&name) {
                        let min_args = if name.starts_with("__sync_") { 2 } else { 3 };
                        if args.len() == min_args {
                            let result = Exp::AtomicFetch {
                                op,
                                ptr: Box::new(args[0].clone()),
                                arg: Box::new(args[1].clone()),
                                return_old: Self::atomic_fetch_returns_old(&name),
                            };
                            return Ok(Self::atomic_after_args(&args[2..], result));
                        }
                    }
                    if name == "__builtin_choose_expr" && args.len() == 3 {
                        let condition = self
                            .eval_integer_constant_exp_with_layout(&args[0])
                            .ok_or_else(|| {
                                self.format_error(
                                    "__builtin_choose_expr requires an integer constant condition",
                                )
                            })?;
                        if condition != 0 {
                            return Ok(args[1].clone());
                        }
                        return Ok(args[2].clone());
                    }
                    if matches!(name.as_str(), "__builtin_unreachable" | "__builtin_trap") {
                        return Ok(Exp::Unreachable);
                    }
                    if self.lookup_value_type(&name).is_some() || name.starts_with("__builtin_") {
                        Ok(Exp::FunctionCall(name, args))
                    } else if !self.options.no_builtin && memory_builtin(&name).is_some() {
                        Ok(Exp::FunctionCall(format!("__builtin_{name}"), args))
                    } else {
                        Ok(Exp::ImplicitFunctionCall(name, args))
                    }
                } else if let Some(val) = self.lookup_enum_constant(&name) {
                    Ok(val)
                } else if self.lookup_value_type(&name).is_none() {
                    match name.as_str() {
                        "true" => Ok(Exp::Constant(1)),
                        "false" => Ok(Exp::Constant(0)),
                        "nullptr" | "__nullptr" => Ok(Self::nullptr_expression()),
                        _ => Ok(Exp::Var(name)),
                    }
                } else {
                    Ok(Exp::Var(name))
                }
            }
            Some(Token::OpenParen) => {
                if self.pos + 1 < self.tokens.len() && self.tokens[self.pos + 1] == Token::OpenBrace
                {
                    return self.parse_statement_expression();
                }
                if let Some(exp) = self.parse_parenthesized_literal()? {
                    return Ok(exp);
                }
                self.advance()?;
                let exp = self.parse_expression()?;
                self.expect_token(Token::CloseParen)?;
                Ok(exp)
            }
            other => Err(self.format_error(&format!("expected expression, found {:?}", other))),
        }
    }

    pub(super) fn parse_parenthesized_literal(&mut self) -> ParseResult<Option<Exp>> {
        let save = self.pos;
        let mut scan = self.pos;
        let mut parens = 0;
        while matches!(self.tokens.get(scan), Some(Token::OpenParen)) {
            if matches!(self.tokens.get(scan + 1), Some(Token::OpenBrace)) {
                self.pos = save;
                return Ok(None);
            }
            parens += 1;
            scan += 1;
        }
        let Some(literal) = self.tokens.get(scan).cloned() else {
            self.pos = save;
            return Ok(None);
        };
        for offset in 1..=parens {
            if !matches!(self.tokens.get(scan + offset), Some(Token::CloseParen)) {
                self.pos = save;
                return Ok(None);
            }
        }
        self.pos = scan + parens + 1;
        let exp = match literal {
            Token::IntLiteral(val) if val >= i32::MIN as i64 && val <= i32::MAX as i64 => {
                Exp::Constant(val)
            }
            Token::IntLiteral(val) => Exp::LongConstant(val),
            Token::LongLiteral(val) => Exp::LongConstant(val),
            Token::Int128Literal(val) => Exp::Int128Constant(val),
            Token::UIntLiteral(val) if val > u32::MAX as i64 => Exp::ULongConstant(val),
            Token::UIntLiteral(val) => Exp::UIntConstant(val),
            Token::ULongLiteral(val) => Exp::ULongConstant(val),
            Token::UInt128Literal(val) => Exp::UInt128Constant(val),
            Token::DoubleLiteral(val) => Exp::DoubleConstant(val),
            Token::FloatLiteral(val) => {
                Exp::Cast(CType::Float, None, Box::new(Exp::DoubleConstant(val)))
            }
            Token::LongDoubleLiteral(val) => {
                Exp::LongDoubleConstant(LongDouble::parse(&val, self.target)?)
            }
            Token::ImaginaryIntLiteral(val) => Exp::ImaginaryIntConstant(val),
            Token::ImaginaryLiteral(literal) => {
                Exp::ImaginaryConstant(Box::new(self.floating_constant(*literal)?))
            }
            token @ (Token::CharLiteral(_)
            | Token::HighByteCharLiteral(_)
            | Token::WideCharLiteral(_)
            | Token::Utf8CharLiteral(_)
            | Token::Utf16CharLiteral(_)
            | Token::Utf32CharLiteral(_)) => self
                .character_literal_exp(&token)
                .expect("character literal token"),
            _ => {
                self.pos = save;
                return Ok(None);
            }
        };
        Ok(Some(exp))
    }

    pub(super) fn parse_arg_list(&mut self) -> ParseResult<Vec<Exp>> {
        if self.at(&Token::CloseParen) {
            return Ok(Vec::new());
        }
        let mut args = vec![self.parse_assignment()?];
        while self.eat(&Token::Comma) {
            args.push(self.parse_assignment()?);
        }
        Ok(args)
    }
}
