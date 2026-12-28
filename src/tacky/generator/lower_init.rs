//! TACKY lowering for initializer lists and static initializers, plus
//! per-function emission. Continuation of `impl TackyGen` (see mod.rs).

use super::*;

impl TackyGen {
    pub(super) fn checked_offset(base: i64, delta: usize, context: &str) -> TackyResult<i64> {
        let delta = i64::try_from(delta).map_err(|_| format!("{context} offset is too large"))?;
        base.checked_add(delta)
            .ok_or_else(|| format!("{context} offset overflows"))
    }

    fn checked_usize_indexed_offset(
        base: usize,
        index: usize,
        element_size: usize,
        context: &str,
    ) -> TackyResult<usize> {
        let delta = index
            .checked_mul(element_size)
            .ok_or_else(|| format!("{context} offset is too large"))?;
        base.checked_add(delta)
            .ok_or_else(|| format!("{context} offset overflows"))
    }

    pub(super) fn emit_string_units_to_local_array(
        &mut self,
        arr_name: &str,
        units: impl IntoIterator<Item = i64>,
        scalar_type: CType,
        base_offset: i64,
        max_bytes: usize,
    ) -> TackyResult<()> {
        let elem_size = scalar_type.size() as usize;
        if elem_size == 0 {
            return Ok(());
        }
        let max_units = max_bytes / elem_size;
        for (i, unit) in units.into_iter().take(max_units).enumerate() {
            let src = self.fresh_tmp(scalar_type);
            self.emit(TackyInstr::Copy {
                src: TackyVal::Constant(unit),
                dst: src.clone(),
            });
            self.emit(TackyInstr::CopyToOffset {
                src,
                dst_name: arr_name.to_string(),
                offset: Self::checked_offset(
                    base_offset,
                    i.checked_mul(elem_size)
                        .ok_or_else(|| "string initializer offset is too large".to_string())?,
                    "string initializer",
                )?,
            });
        }
        Ok(())
    }

    pub(super) fn emit_prefixed_string_to_local_array(
        &mut self,
        arr_name: &str,
        init: &Exp,
        scalar_type: CType,
        base_offset: i64,
        max_bytes: usize,
    ) -> TackyResult<()> {
        match init {
            Exp::WideStringLiteral(s) | Exp::Utf32StringLiteral(s) => {
                self.emit_string_units_to_local_array(
                    arr_name,
                    s.chars().map(|ch| ch as i64),
                    scalar_type,
                    base_offset,
                    max_bytes,
                )?;
            }
            Exp::Utf16StringLiteral(s) => {
                self.emit_string_units_to_local_array(
                    arr_name,
                    s.encode_utf16().map(i64::from),
                    scalar_type,
                    base_offset,
                    max_bytes,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn emit_struct_member_initializer(
        &mut self,
        arr_name: &str,
        mem: &StructMember,
        value: &Exp,
        offset: i64,
    ) -> TackyResult<()> {
        if mem.bit_width.is_some() {
            let (val, val_type) = self.emit_exp(value.clone())?;
            let val_conv = self.convert_to(val, val_type, mem.member_type);
            self.store_bit_field_to_absolute_offset(arr_name.to_string(), mem, offset, val_conv)?;
            return Ok(());
        }

        self.emit_initializer_value_at(arr_name, &mem.member_full_type, value, offset)
    }

    pub(super) fn eval_designator_index(exp: &Exp) -> Option<i64> {
        // Literals and arithmetic use checked evaluation (overflow is an
        // error); casts, sizeof, conditionals, ... use the general constant
        // evaluator (Ruby prism's token tables in mruby).
        match exp {
            Exp::Constant(_)
            | Exp::LongConstant(_)
            | Exp::UIntConstant(_)
            | Exp::ULongConstant(_)
            | Exp::Unary(_, _)
            | Exp::Binary(_, _, _) => Self::eval_designator_index_simple(exp),
            _ => eval_static_integer_constant_exp(exp).map(|value| value.value),
        }
    }

    fn eval_designator_index_simple(exp: &Exp) -> Option<i64> {
        match exp {
            Exp::Constant(c)
            | Exp::LongConstant(c)
            | Exp::UIntConstant(c)
            | Exp::ULongConstant(c) => Some(*c),
            Exp::Unary(UnaryOp::Negate, inner) => Self::eval_designator_index(inner)?.checked_neg(),
            Exp::Unary(UnaryOp::Complement, inner) => {
                Self::eval_designator_index(inner).map(|v| !v)
            }
            Exp::Unary(UnaryOp::LogicalNot, inner) => {
                Self::eval_designator_index(inner).map(|v| (v == 0) as i64)
            }
            Exp::Binary(op, left, right) => {
                let left = Self::eval_designator_index(left)?;
                if (matches!(op, BinaryOp::LogicalAnd) && left == 0)
                    || (matches!(op, BinaryOp::LogicalOr) && left != 0)
                {
                    return Some((left != 0) as i64);
                }
                let right = Self::eval_designator_index(right)?;
                match op {
                    BinaryOp::Add => left.checked_add(right),
                    BinaryOp::Sub => left.checked_sub(right),
                    BinaryOp::Mul => left.checked_mul(right),
                    BinaryOp::Div => left.checked_div(right),
                    BinaryOp::Mod => left.checked_rem(right),
                    BinaryOp::BitwiseAnd => Some(left & right),
                    BinaryOp::BitwiseNand => Some(!(left & right)),
                    BinaryOp::BitwiseOr => Some(left | right),
                    BinaryOp::BitwiseXor => Some(left ^ right),
                    BinaryOp::ShiftLeft => u32::try_from(right)
                        .ok()
                        .and_then(|amount| left.checked_shl(amount)),
                    BinaryOp::ShiftRight => u32::try_from(right)
                        .ok()
                        .and_then(|amount| left.checked_shr(amount)),
                    BinaryOp::LogicalAnd => Some((left != 0 && right != 0) as i64),
                    BinaryOp::LogicalOr => Some((left != 0 || right != 0) as i64),
                    BinaryOp::Equal => Some((left == right) as i64),
                    BinaryOp::NotEqual => Some((left != right) as i64),
                    BinaryOp::LessThan => Some((left < right) as i64),
                    BinaryOp::GreaterThan => Some((left > right) as i64),
                    BinaryOp::LessEqual => Some((left <= right) as i64),
                    BinaryOp::GreaterEqual => Some((left >= right) as i64),
                }
            }
            _ => None,
        }
    }

    pub(super) fn statement_contains_label(stmt: &Statement) -> bool {
        match stmt {
            Statement::Label(_, _) | Statement::Case { .. } | Statement::Default { .. } => true,
            Statement::Block(block) => block.iter().any(|item| {
                matches!(item, BlockItem::Statement(stmt) if Self::statement_contains_label(stmt))
            }),
            Statement::If(_, then_stmt, else_stmt) => {
                Self::statement_contains_label(then_stmt)
                    || else_stmt
                        .as_deref()
                        .is_some_and(Self::statement_contains_label)
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Switch { body, .. } => Self::statement_contains_label(body),
            _ => false,
        }
    }

    pub(super) fn prune_unreachable_prefix_to_label(stmt: Statement) -> Option<Statement> {
        match stmt {
            Statement::Label(_, _) | Statement::Case { .. } | Statement::Default { .. } => {
                Some(stmt)
            }
            Statement::Block(block) => {
                let mut out = Vec::new();
                let mut found = false;
                for item in block {
                    if found {
                        out.push(item);
                        continue;
                    }
                    match item {
                        BlockItem::Statement(stmt) => {
                            if let Some(pruned) = Self::prune_unreachable_prefix_to_label(stmt) {
                                out.push(BlockItem::Statement(pruned));
                                found = true;
                            }
                        }
                        BlockItem::Declaration(mut decl) => {
                            // A jump skips initializers, not lexical declarations.
                            // The label may still use the object's type and storage.
                            if let Declaration::VarDecl(v) = &mut decl {
                                if v.storage_class.is_none() {
                                    v.init = None;
                                }
                            }
                            out.push(BlockItem::Declaration(decl));
                        }
                        BlockItem::SourceLine(_) => out.push(item),
                    }
                }
                found.then_some(Statement::Block(out))
            }
            // Keep the containing flow for a label inside a loop, a switch
            // or either arm of a nested conditional. Dropping the container
            // also drops loop backedges and the targets of break/continue.
            _ if Self::statement_contains_label(&stmt) => Some(stmt),
            _ => None,
        }
    }

    pub(super) fn array_scalar_type(ft: &FullType) -> CType {
        let mut t = ft;
        while let FullType::Array { elem, .. } = t {
            t = elem;
        }
        t.to_ctype()
    }

    pub(super) fn emit_initializer_value_at(
        &mut self,
        arr_name: &str,
        target_ft: &FullType,
        value: &Exp,
        offset: i64,
    ) -> TackyResult<()> {
        if target_ft.is_complex() {
            let (elem_type, elem_size) = match target_ft {
                FullType::Vector { elem, .. } => {
                    (elem.to_ctype(), elem.byte_size_with(&self.struct_defs))
                }
                _ => (CType::Double, 8),
            };
            match value {
                Exp::ArrayInit(elems) => {
                    if let Some(first) = elems.first() {
                        if elems.len() == 1 && self.typeof_exp(first).is_complex() {
                            let (val, val_type) = self.emit_exp(first.clone())?;
                            let val_ft = self.val_full_type(&val);
                            self.emit_complex_value_to_offset(
                                arr_name, target_ft, val, val_type, val_ft, offset,
                            )?;
                            return Ok(());
                        }
                        let (val, val_type) = self.emit_exp(first.clone())?;
                        let real = self.convert_to(val, val_type, elem_type);
                        self.emit(TackyInstr::CopyToOffset {
                            src: real,
                            dst_name: arr_name.to_string(),
                            offset,
                        });
                    }
                    if let Some(second) = elems.get(1) {
                        let (val, val_type) = self.emit_exp(second.clone())?;
                        let imag = self.convert_to(val, val_type, elem_type);
                        self.emit(TackyInstr::CopyToOffset {
                            src: imag,
                            dst_name: arr_name.to_string(),
                            offset: Self::checked_offset(offset, elem_size, "complex initializer")?,
                        });
                    }
                }
                _ => {
                    let (val, val_type) = self.emit_exp(value.clone())?;
                    let val_ft = self.val_full_type(&val);
                    self.emit_complex_value_to_offset(
                        arr_name, target_ft, val, val_type, val_ft, offset,
                    )?;
                }
            }
            return Ok(());
        }
        match (target_ft, value) {
            (FullType::Struct(_), _) => {
                let struct_size = target_ft.byte_size_with(&self.struct_defs);
                let (val, val_type) = self.emit_exp(value.clone())?;
                let src_addr = if val_type == CType::Pointer {
                    val
                } else {
                    self.get_struct_addr(val)
                };
                let dst_addr = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::GetAddress {
                    src: TackyVal::Var(arr_name.to_string()),
                    dst: dst_addr.clone(),
                });
                let target_addr = self.fresh_tmp(CType::Pointer);
                if offset > 0 {
                    self.emit(TackyInstr::Binary {
                        op: TackyBinaryOp::Add,
                        left: dst_addr,
                        right: TackyVal::Constant(offset),
                        dst: target_addr.clone(),
                    });
                } else {
                    self.emit(TackyInstr::Copy {
                        src: dst_addr,
                        dst: target_addr.clone(),
                    });
                }
                self.emit_struct_copy_ptr_to_ptr(src_addr, target_addr, struct_size);
            }
            _ => {
                self.assert_pointer_initializer_assignable(target_ft, value)?;
                let target_type = target_ft.to_ctype();
                let (val, val_type) = self.emit_exp(value.clone())?;
                let val_conv = self.convert_to(val, val_type, target_type);
                self.emit(TackyInstr::CopyToOffset {
                    src: val_conv,
                    dst_name: arr_name.to_string(),
                    offset,
                });
            }
        }
        Ok(())
    }

    /// Stores one value matched by `match_initializer`.
    pub(super) fn put_static_initializer(
        &mut self,
        builder: &mut StaticInitBuilder,
        base_ft: &FullType,
        init: &Exp,
        base_offset: usize,
    ) -> TackyResult<()> {
        if base_ft.is_complex() {
            let (elem_type, elem_size) = match base_ft {
                FullType::Vector { elem, .. } => {
                    (elem.to_ctype(), elem.byte_size_with(&self.struct_defs))
                }
                _ => (CType::Double, 8),
            };
            match init {
                Exp::ArrayInit(elems) => {
                    if let Some(first) = elems.first() {
                        let v = self.eval_static_constant_init(&Some(first.clone()))?;
                        let cv = convert_init_value(v, elem_type);
                        builder.put(base_offset, make_static_init(cv, elem_type))?;
                    }
                    if let Some(second) = elems.get(1) {
                        let v = self.eval_static_constant_init(&Some(second.clone()))?;
                        let cv = convert_init_value(v, elem_type);
                        let offset = base_offset
                            .checked_add(elem_size)
                            .ok_or_else(|| "static initializer offset is too large".to_string())?;
                        builder.put(offset, make_static_init(cv, elem_type))?;
                    }
                }
                _ => {
                    let value = self
                        .eval_static_complex_constant_init(init)
                        .ok_or_else(|| "Static complex initializer must be constant".to_string())?;
                    let cv = convert_init_value(value.real, elem_type);
                    builder.put(base_offset, make_static_init(cv, elem_type))?;
                    let cv = convert_init_value(value.imag, elem_type);
                    let offset = base_offset
                        .checked_add(elem_size)
                        .ok_or_else(|| "static initializer offset is too large".to_string())?;
                    builder.put(offset, make_static_init(cv, elem_type))?;
                }
            }
            return Ok(());
        }
        if let Exp::Cast(_, cast_ft, inner) = init {
            // A GNU union cast selects the matching member, including
            // functions resolved to an address in a static test table.
            if let FullType::Struct(tag) = base_ft {
                if cast_ft.as_ref() == Some(base_ft) && !matches!(inner.as_ref(), Exp::ArrayInit(_))
                {
                    if let Some(def) = self.struct_defs.get(tag).filter(|def| def.is_union) {
                        let source = self.typeof_exp(inner).decay();
                        if let Some(member) = def
                            .members
                            .iter()
                            .find(|m| m.member_full_type == source && m.bit_width.is_none())
                        {
                            let member_type = member.member_full_type.clone();
                            return self.put_static_initializer(
                                builder,
                                &member_type,
                                inner,
                                base_offset,
                            );
                        }
                    }
                }
            }
            // An array compound literal initializing a pointer is an address,
            // handled by the pointer arms below.
            let array_literal_to_pointer =
                base_ft.is_pointer() && matches!(cast_ft, Some(FullType::Array { .. }));
            if let (Exp::ArrayInit(elems), false) = (inner.as_ref(), array_literal_to_pointer) {
                if base_ft.is_array() || base_ft.is_struct() || base_ft.is_vector() {
                    return self.put_static_initializer(builder, base_ft, inner, base_offset);
                }
                if let [value] = elems.as_slice() {
                    return self.put_static_initializer(builder, base_ft, value, base_offset);
                }
            }
        }
        match (base_ft, init) {
            (FullType::Array { size: 0, .. }, Exp::StringLiteral(s))
                if Self::is_one_dimensional_char_array(base_ft) =>
            {
                builder.put(base_offset, StaticInit::StringInit(s.clone(), true))?;
            }
            (FullType::Array { elem, size }, Exp::WideStringLiteral(s))
                if !elem.to_ctype().is_char() =>
            {
                let elem_size = elem
                    .checked_byte_size_with(&self.struct_defs)
                    .ok_or_else(|| "static initializer element size is too large".to_string())?;
                for (index, ch) in s.chars().take(*size).enumerate() {
                    self.put_static_initializer(
                        builder,
                        elem,
                        &Exp::Constant(ch as i64),
                        Self::checked_usize_indexed_offset(
                            base_offset,
                            index,
                            elem_size,
                            "static initializer",
                        )?,
                    )?;
                }
            }
            (FullType::Array { elem, size }, Exp::Utf16StringLiteral(s))
                if !elem.to_ctype().is_char() =>
            {
                let elem_size = elem
                    .checked_byte_size_with(&self.struct_defs)
                    .ok_or_else(|| "static initializer element size is too large".to_string())?;
                for (index, unit) in s.encode_utf16().take(*size).enumerate() {
                    self.put_static_initializer(
                        builder,
                        elem,
                        &Exp::Constant(i64::from(unit)),
                        Self::checked_usize_indexed_offset(
                            base_offset,
                            index,
                            elem_size,
                            "static initializer",
                        )?,
                    )?;
                }
            }
            (FullType::Array { elem, size }, Exp::Utf32StringLiteral(s))
                if !elem.to_ctype().is_char() =>
            {
                let elem_size = elem.byte_size_with(&self.struct_defs);
                for (index, ch) in s.chars().take(*size).enumerate() {
                    self.put_static_initializer(
                        builder,
                        elem,
                        &Exp::Constant(ch as i64),
                        Self::checked_usize_indexed_offset(
                            base_offset,
                            index,
                            elem_size,
                            "static initializer",
                        )?,
                    )?;
                }
            }
            (FullType::Array { elem, size }, Exp::StringLiteral(s)) => {
                let total_bytes = elem
                    .checked_byte_size_with(&self.struct_defs)
                    .and_then(|elem_size| elem_size.checked_mul(*size))
                    .ok_or_else(|| "string initializer size is too large".to_string())?;
                let string_bytes = c_string_byte_len(s);
                let null_terminated = string_bytes < total_bytes;
                let str_to_write = if string_bytes <= total_bytes {
                    s.clone()
                } else {
                    c_string_truncate_bytes(s, total_bytes)
                };
                builder.put(
                    base_offset,
                    StaticInit::StringInit(str_to_write, null_terminated),
                )?;
            }
            (FullType::Scalar(ctype), Exp::Conditional(cond, yes, no))
                if ctype.size() == 8
                    && !ctype.is_floating()
                    && [yes, no].iter().any(|arm| {
                        matches!(arm.as_ref(), Exp::Cast(CType::Long | CType::ULong, _, _))
                    }) =>
            {
                let take_yes = eval_static_condition(
                    cond,
                    &self.struct_defs,
                    &self.full_types,
                    &self.static_const_values,
                )
                .ok_or_else(|| non_constant_static_initializer(init))?;
                self.put_static_initializer(
                    builder,
                    base_ft,
                    if take_yes { yes } else { no },
                    base_offset,
                )?;
            }
            // `(intptr_t)"str"` / `(long)&object`: an address constant cast to a
            // pointer-sized integer is a relocatable static initializer in
            // GCC and Clang (git's OPT_* tables).
            (FullType::Scalar(ctype), Exp::Cast(cast_type, _, inner))
                if ctype.size() as usize == pointer_size()
                    && !ctype.is_floating()
                    && cast_type.size() as usize == pointer_size()
                    && !cast_type.is_floating()
                    && (matches!(inner.as_ref(), Exp::StringLiteral(_))
                        || matches!(
                            self.static_pointer_initializer(inner),
                            Some(StaticInit::PointerInit(_) | StaticInit::PointerInitOffset(..))
                        )) =>
            {
                let pointer = match inner.as_ref() {
                    Exp::StringLiteral(s) => StaticInit::PointerInit(self.make_string_constant(s)),
                    _ => self
                        .static_pointer_initializer(inner)
                        .ok_or_else(|| non_constant_static_initializer(init))?,
                };
                builder.put(base_offset, pointer)?;
            }
            (FullType::Pointer(_), Exp::StringLiteral(s)) => {
                self.assert_pointer_initializer_assignable(base_ft, init)?;
                let label = self.make_string_constant(s);
                builder.put(base_offset, StaticInit::PointerInit(label))?;
            }
            (FullType::Pointer(_), Exp::WideStringLiteral(s)) => {
                self.assert_pointer_initializer_assignable(base_ft, init)?;
                let label = self.make_raw_string_constant(
                    wide_string_bytes_with_null(s),
                    FullType::Array {
                        elem: Box::new(FullType::Scalar(CType::wchar_for(self.target))),
                        size: s.chars().count() + 1,
                    },
                    FullType::Scalar(CType::Int).alignment(),
                );
                builder.put(base_offset, StaticInit::PointerInit(label))?;
            }
            (FullType::Pointer(_), Exp::Utf16StringLiteral(s)) => {
                self.assert_pointer_initializer_assignable(base_ft, init)?;
                let label = self.make_raw_string_constant(
                    utf16_string_bytes_with_null(s),
                    FullType::Array {
                        elem: Box::new(FullType::Scalar(CType::UShort)),
                        size: s.encode_utf16().count() + 1,
                    },
                    FullType::Scalar(CType::UShort).alignment(),
                );
                builder.put(base_offset, StaticInit::PointerInit(label))?;
            }
            (FullType::Pointer(_), Exp::Utf32StringLiteral(s)) => {
                self.assert_pointer_initializer_assignable(base_ft, init)?;
                let label = self.make_raw_string_constant(
                    utf32_string_bytes_with_null(s),
                    FullType::Array {
                        elem: Box::new(FullType::Scalar(CType::UInt)),
                        size: s.chars().count() + 1,
                    },
                    FullType::Scalar(CType::UInt).alignment(),
                );
                builder.put(base_offset, StaticInit::PointerInit(label))?;
            }
            (FullType::Vector { elem, lanes, .. }, Exp::ArrayInit(elems)) => {
                let elem_size = elem.byte_size_with(&self.struct_defs);
                for (index, elem_init) in elems.iter().take(*lanes).enumerate() {
                    self.put_static_initializer(
                        builder,
                        elem,
                        elem_init,
                        Self::checked_usize_indexed_offset(
                            base_offset,
                            index,
                            elem_size,
                            "static initializer",
                        )?,
                    )?;
                }
            }
            (FullType::Pointer(_), _) => {
                self.assert_pointer_initializer_assignable(base_ft, init)?;
                if let Some(ptr_init) = self.static_pointer_initializer(init) {
                    builder.put(base_offset, ptr_init)?;
                } else {
                    let v = self.eval_static_constant_init(&Some(init.clone()))?;
                    let cv = convert_init_value(v, CType::Pointer);
                    builder.put(base_offset, make_static_init(cv, CType::Pointer))?;
                }
            }
            (FullType::Scalar(ctype), _) => {
                // An integer field may hold an address plus a byte offset, even
                // when the enclosing initializer is a nested aggregate.
                if matches!(init, Exp::Binary(BinaryOp::Add | BinaryOp::Sub, _, _))
                    && self.has_static_address_base(init)
                {
                    if let Some(address) =
                        self.static_symbol_offset_integer_initializer(init, *ctype)
                    {
                        builder.put(base_offset, address)?;
                        return Ok(());
                    }
                }
                if let Some(label_diff) = self.static_label_diff_initializer(init, *ctype) {
                    builder.put(base_offset, label_diff)?;
                    return Ok(());
                }
                if let Some(pointer_diff) = self.static_pointer_diff_integer(init) {
                    builder.put(base_offset, make_static_init(pointer_diff, *ctype))?;
                    return Ok(());
                }
                if matches!(ctype, CType::Int128 | CType::UInt128) {
                    let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                        init,
                        &self.struct_defs,
                        &self.full_types,
                        &self.static_const_values,
                        &self.static_wide_const_values,
                    )
                    .ok_or_else(|| non_constant_static_initializer(init))?;
                    builder.put(
                        base_offset,
                        make_static_wide_integer_init(
                            cast_static_wide_integer(value, *ctype),
                            *ctype,
                        ),
                    )?;
                    return Ok(());
                }
                if let Some(value) = self.wide_float_init(*ctype, init) {
                    return builder.put(base_offset, value);
                }
                let v = self.eval_static_scalar_init_for_type(&Some(init.clone()), *ctype)?;
                let cv = convert_init_value(v, *ctype);
                builder.put(base_offset, make_static_init(cv, *ctype))?;
            }
            _ => {
                return Err(format!(
                    "unsupported static aggregate initializer for {:?}",
                    base_ft
                ))
            }
        }
        Ok(())
    }

    pub(super) fn eval_static_constant_init(
        &self,
        init: &Option<Exp>,
    ) -> TackyResult<StaticScalarValue> {
        if let Some(exp) = init {
            eval_static_integer_constant_exp_with_context_and_values(
                exp,
                &self.struct_defs,
                &self.full_types,
                &self.static_const_values,
            )
            .map(StaticIntegerConstant::as_scalar_value)
            .ok_or_else(|| non_constant_static_initializer(exp))
        } else {
            Ok(StaticScalarValue::integer(0))
        }
    }

    pub(super) fn eval_static_scalar_init_for_type(
        &self,
        init: &Option<Exp>,
        target: CType,
    ) -> TackyResult<StaticScalarValue> {
        if let Some(Exp::ArrayInit(items)) = init {
            match items.as_slice() {
                [] => return Ok(StaticScalarValue::integer(0)),
                [item] => {
                    return self.eval_static_scalar_init_for_type(&Some(item.clone()), target)
                }
                _ => {}
            }
        }
        if target.is_floating() {
            if let Some(exp) = init {
                if matches!(
                    eval_static_integer_expr_ctype(exp, &self.full_types),
                    Some(CType::Int128 | CType::UInt128)
                ) {
                    let cast = Exp::Cast(target, None, Box::new(exp.clone()));
                    return self.eval_static_constant_init(&Some(cast));
                }
            }
            return self.eval_static_constant_init(init);
        }
        let Some(exp) = init else {
            return Ok(StaticScalarValue::integer(0));
        };
        if target == CType::Bool
            && matches!(
                eval_static_integer_expr_ctype(exp, &self.full_types),
                Some(CType::Int128 | CType::UInt128)
            )
        {
            let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                exp,
                &self.struct_defs,
                &self.full_types,
                &self.static_const_values,
                &self.static_wide_const_values,
            )
            .ok_or_else(|| non_constant_static_initializer(exp))?;
            return Ok(static_wide_integer_as_narrow_constant(value, target).as_scalar_value());
        }
        if let Some(value) = eval_static_integer_constant_exp_with_context_and_values(
            exp,
            &self.struct_defs,
            &self.full_types,
            &self.static_const_values,
        ) {
            return Ok(value.as_scalar_value());
        }
        if let Some(value) = eval_static_wide_integer_constant_exp_with_context_and_values(
            exp,
            &self.struct_defs,
            &self.full_types,
            &self.static_const_values,
            &self.static_wide_const_values,
        ) {
            return Ok(static_wide_integer_as_narrow_constant(value, target).as_scalar_value());
        }
        Err(non_constant_static_initializer(exp))
    }

    pub(super) fn eval_static_complex_constant_init(
        &self,
        init: &Exp,
    ) -> Option<StaticComplexValue> {
        let zero = StaticScalarValue::integer(0);
        match init {
            Exp::ImaginaryIntConstant(value) => Some(StaticComplexValue {
                real: zero,
                imag: StaticScalarValue::integer(*value),
            }),
            Exp::ImaginaryConstant(value) => Some(StaticComplexValue {
                real: zero,
                imag: self
                    .eval_static_constant_init(&Some((**value).clone()))
                    .ok()?,
            }),
            Exp::Unary(UnaryOp::Negate, inner) => {
                let value = self.eval_static_complex_constant_init(inner)?;
                Some(StaticComplexValue {
                    real: neg_static_init_value(value.real),
                    imag: neg_static_init_value(value.imag),
                })
            }
            Exp::Binary(
                op @ (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div),
                left,
                right,
            ) => {
                let left_value = self.eval_static_complex_constant_init(left)?;
                let right_value = self.eval_static_complex_constant_init(right)?;
                let left_real = static_init_value_to_f64(left_value.real);
                let left_imag = static_init_value_to_f64(left_value.imag);
                let right_real = static_init_value_to_f64(right_value.real);
                let right_imag = static_init_value_to_f64(right_value.imag);
                let (real, imag) = match op {
                    BinaryOp::Add => (left_real + right_real, left_imag + right_imag),
                    BinaryOp::Sub => (left_real - right_real, left_imag - right_imag),
                    BinaryOp::Mul => (
                        left_real * right_real - left_imag * right_imag,
                        left_real * right_imag + left_imag * right_real,
                    ),
                    BinaryOp::Div => {
                        let denom = right_real * right_real + right_imag * right_imag;
                        (
                            (left_real * right_real + left_imag * right_imag) / denom,
                            (left_imag * right_real - left_real * right_imag) / denom,
                        )
                    }
                    _ => unreachable!(),
                };
                Some(StaticComplexValue {
                    real: StaticScalarValue::double_bits(real),
                    imag: StaticScalarValue::double_bits(imag),
                })
            }
            _ => {
                let value = self.eval_static_constant_init(&Some(init.clone())).ok()?;
                Some(StaticComplexValue {
                    real: value,
                    imag: zero,
                })
            }
        }
    }

    /// Handle a variable declaration (arrays, scalars, static, etc.)
    pub(super) fn emit_var_decl(&mut self, vd: VarDeclaration) -> TackyResult<()> {
        self.remember_volatile(&vd);
        if let Some(StorageClass::ArgumentRegister(reg)) = vd.storage_class {
            self.asm_registers.insert(vd.name.clone(), reg);
        }
        if let Some(alignment) = vd.alignment {
            self.symbol_alignments
                .insert(vd.name.clone(), alignment.get());
        }
        let is_thread_local = vd
            .storage_class
            .as_ref()
            .is_some_and(StorageClass::is_thread_local);
        // Static arrays
        if vd.array_dims.is_some()
            && vd
                .storage_class
                .as_ref()
                .is_some_and(StorageClass::is_static)
        {
            let base_type = vd.var_type;
            let full_type = vd
                .decl_full_type
                .clone()
                .unwrap_or_else(|| FullType::from_decl(base_type, vd.ptr_info, &vd.array_dims));
            let total_bytes = full_type.byte_size_with(&self.struct_defs);
            let align = {
                let elem_align = {
                    let mut t = &full_type;
                    while let FullType::Array { elem, .. } = t {
                        t = elem;
                    }
                    if let FullType::Struct(tag) = t {
                        self.struct_defs.get(tag).map(|d| d.alignment).unwrap_or(1)
                    } else {
                        std::cmp::max(base_type.size() as usize, 1)
                    }
                };
                if total_bytes >= 16 {
                    std::cmp::max(elem_align, 16)
                } else {
                    std::cmp::max(elem_align, 1)
                }
            };
            let align = vd.alignment.map_or(align, |a| a.get().max(align));
            self.register_var(&vd.name, full_type.clone());
            let init_values = if let Some(ref init_exp) = vd.init {
                self.build_static_initializer(&full_type, init_exp)?
            } else {
                vec![StaticInit::ZeroInit(total_bytes)]
            };
            self.static_vars.push(TackyStaticVar {
                name: vd.name.clone(),
                global: false,
                thread_local: is_thread_local,
                alignment: align,
                init_values,
                tentative: false,
            });
            return Ok(());
        }

        // Local arrays
        if vd.array_dims.is_some() {
            let base_type = vd.var_type;
            let full_type = vd
                .decl_full_type
                .clone()
                .unwrap_or_else(|| FullType::from_decl(base_type, vd.ptr_info, &vd.array_dims));
            let total_bytes = full_type.byte_size_with(&self.struct_defs);
            self.register_var(&vd.name, full_type.clone());
            self.array_sizes.insert(vd.name.clone(), total_bytes);
            // Block scope controls visibility, not storage. Even an
            // incomplete extern array decays to a link-time address.
            if vd
                .storage_class
                .as_ref()
                .is_some_and(StorageClass::is_extern)
            {
                self.extern_vars.push(vd.name);
                return Ok(());
            }
            // Aggregate initializers zero-fill omitted elements; uninitialized automatic arrays do not.
            if vd.init.is_some() {
                self.zero_init_local(&vd.name, total_bytes);
            }
            if let Some(init) = &vd.init {
                self.emit_aggregate_initializer(&vd.name, &full_type, init)?;
            }
            return Ok(());
        }

        // Struct variable
        if let Some(FullType::Struct(ref tag)) = vd.decl_full_type {
            let tag = tag.clone();
            let def = self
                .struct_defs
                .get(&tag)
                .cloned()
                .ok_or_else(|| format!("Undefined struct: {}", tag))?;
            let struct_size = def.size;
            let struct_align = def.alignment;
            let ft = FullType::Struct(tag.clone());

            if vd
                .storage_class
                .as_ref()
                .is_some_and(StorageClass::is_static)
            {
                self.register_var(&vd.name, ft.clone());
                self.array_sizes.insert(vd.name.clone(), struct_size);
                let init_values = if let Some(ref init) = vd.init {
                    self.build_static_initializer(&ft, init)?
                } else {
                    vec![StaticInit::ZeroInit(struct_size)]
                };
                self.static_vars.push(TackyStaticVar {
                    name: vd.name.clone(),
                    global: false,
                    thread_local: is_thread_local,
                    alignment: vd
                        .alignment
                        .map_or(struct_align, |a| a.get().max(struct_align)),
                    init_values,
                    tentative: false,
                });
                return Ok(());
            }

            if vd
                .storage_class
                .as_ref()
                .is_some_and(StorageClass::is_extern)
            {
                self.register_var(&vd.name, ft);
                self.extern_vars.push(vd.name);
                return Ok(());
            }
            self.register_var(&vd.name, ft);
            self.array_sizes.insert(vd.name.clone(), struct_size);
            // Aggregate initializers zero-fill omitted members; uninitialized automatic structs do not.
            let copied = matches!(&vd.init, Some(init)
                if !matches!(init, Exp::ArrayInit(_))
                    && self.typeof_exp(init) == FullType::Struct(tag.clone())
                    && def.vector_member_type(&self.struct_defs).is_some());
            if vd.init.is_some() && !copied {
                self.zero_init_local(&vd.name, struct_size);
            }
            if let Some(init @ Exp::ArrayInit(_)) = &vd.init {
                self.emit_aggregate_initializer(&vd.name, &FullType::Struct(tag), init)?;
            } else if let Some(init) = vd.init {
                // Copy from another struct expression
                let (val, val_type) = self.emit_exp(init)?;
                let rhs_struct_name = if val_type == CType::Struct {
                    if let TackyVal::Var(ref n) = val {
                        Some(n.clone())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(src_name) = rhs_struct_name {
                    self.emit(TackyInstr::CopyStruct {
                        src_name,
                        dst_name: vd.name.clone(),
                    });
                } else {
                    let src_addr = if val_type == CType::Pointer {
                        val
                    } else {
                        self.get_struct_addr(val)
                    };
                    self.emit_struct_copy_to(src_addr, &vd.name, struct_size);
                }
            }
            return Ok(());
        }

        // Use decl_full_type if available (preserves pointer-to-array info)
        let ft = if let Some(ref dft) = vd.decl_full_type {
            dft.clone()
        } else {
            FullType::from_decl(vd.var_type, vd.ptr_info, &None)
        };
        // Regular scalar/pointer variable. Vectors keep their full type for
        // lane operations, but use a storage-width scalar for backend moves.
        let storage_type = self.storage_ctype_for_full(&ft);
        self.var_types.insert(vd.name.clone(), storage_type);
        self.symbol_types.insert(vd.name.clone(), storage_type);
        if let Some(pi) = vd.ptr_info {
            self.ptr_info.insert(vd.name.clone(), pi);
        }
        self.full_types.insert(vd.name.clone(), ft.clone());
        if ft.is_vector() {
            self.array_sizes
                .insert(vd.name.clone(), ft.byte_size_with(&self.struct_defs));
        }
        let target_ft = ft.clone();
        let declaration_is_pointer =
            matches!(target_ft, FullType::Pointer(_)) || vd.var_type == CType::Pointer;
        let init = match vd.init {
            Some(Exp::ArrayInit(mut elems)) if elems.len() == 1 => Some(elems.remove(0)),
            Some(Exp::ArrayInit(elems)) if elems.is_empty() => Some(Exp::Constant(0)),
            other => other,
        };

        if vd
            .storage_class
            .as_ref()
            .is_some_and(StorageClass::is_static)
        {
            // Static pointer initialized with string literal: static char *p = "hello";
            if let (true, Some(init @ Exp::StringLiteral(ref s))) = (declaration_is_pointer, &init)
            {
                self.assert_static_pointer_initializer_assignable(&target_ft, init)?;
                let str_label = self.make_string_constant(s);
                let align = std::cmp::max(vd.var_type.size() as usize, 1);
                let align = vd.alignment.map_or(align, |a| a.get().max(align));
                self.static_vars.push(TackyStaticVar {
                    name: vd.name,
                    global: false,
                    thread_local: is_thread_local,
                    alignment: align,
                    init_values: vec![StaticInit::PointerInit(str_label)],
                    tentative: false,
                });
                return Ok(());
            }
            if declaration_is_pointer {
                if let Some(init) = init.as_ref() {
                    self.assert_static_pointer_initializer_assignable(&target_ft, init)?;
                    if let Some(ptr_init) = self.static_pointer_initializer(init) {
                        let align = std::cmp::max(vd.var_type.size() as usize, 1);
                        let align = vd.alignment.map_or(align, |a| a.get().max(align));
                        self.static_vars.push(TackyStaticVar {
                            name: vd.name,
                            global: false,
                            thread_local: is_thread_local,
                            alignment: align,
                            init_values: vec![ptr_init],
                            tentative: false,
                        });
                        return Ok(());
                    }
                }
            }
            let align = if vd.var_type == CType::Double {
                16
            } else {
                std::cmp::max(vd.var_type.size() as usize, 1)
            };
            let align = vd.alignment.map_or(align, |a| a.get().max(align));
            let init_v = if let Some(exact) = init
                .as_ref()
                .and_then(|exp| self.wide_float_init(vd.var_type, exp))
            {
                exact
            } else if matches!(vd.var_type, CType::Int128 | CType::UInt128) {
                let value = if let Some(init) = init.as_ref() {
                    eval_static_wide_integer_constant_exp_with_context_and_values(
                        init,
                        &self.struct_defs,
                        &self.full_types,
                        &self.static_const_values,
                        &self.static_wide_const_values,
                    )
                    .ok_or_else(|| non_constant_static_initializer(init))?
                } else {
                    StaticWideIntegerConstant::new(0, !vd.var_type.is_signed())
                };
                make_static_wide_integer_init(
                    cast_static_wide_integer(value, vd.var_type),
                    vd.var_type,
                )
            } else {
                let raw_val = self.eval_static_scalar_init_for_type(&init, vd.var_type)?;
                let init_val = convert_init_value(raw_val, vd.var_type);
                make_static_init(init_val, vd.var_type)
            };
            self.static_vars.push(TackyStaticVar {
                name: vd.name,
                global: false,
                thread_local: is_thread_local,
                alignment: align,
                init_values: vec![init_v],
                tentative: false,
            });
        } else if vd
            .storage_class
            .as_ref()
            .is_some_and(StorageClass::is_extern)
        {
            self.extern_vars.push(vd.name);
        } else if let Some(init) = init {
            let vd_name = vd.name.clone();
            let init_for_type = init.clone();
            if ft.is_complex() {
                let size = ft.byte_size_with(&self.struct_defs);
                self.zero_init_local(&vd_name, size);
                if let Exp::ArrayInit(elems) = init {
                    let (elem_ft, elem_type, elem_size) = match &ft {
                        FullType::Vector { elem, .. } => (
                            elem.as_ref().clone(),
                            elem.to_ctype(),
                            elem.byte_size_with(&self.struct_defs),
                        ),
                        _ => (
                            FullType::Scalar(vd.var_type),
                            vd.var_type,
                            vd.var_type.size() as usize,
                        ),
                    };
                    for (index, elem_init) in elems.into_iter().take(2).enumerate() {
                        let (val, val_type) = self.emit_exp(elem_init.clone())?;
                        let val_ft = self.val_full_type(&val);
                        self.assert_assignable_exp_full_type(
                            &elem_ft,
                            &val_ft,
                            &elem_init,
                            "initializer",
                        )?;
                        let converted = self.convert_to(val, val_type, elem_type);
                        self.emit(TackyInstr::CopyToOffset {
                            src: converted,
                            dst_name: vd_name.clone(),
                            offset: Self::checked_offset(
                                0,
                                index.checked_mul(elem_size).ok_or_else(|| {
                                    "complex initializer offset is too large".to_string()
                                })?,
                                "complex initializer",
                            )?,
                        });
                    }
                    return Ok(());
                }
                let (val, val_type) = self.emit_exp(init)?;
                let val_ft = self.val_full_type(&val);
                self.assert_assignable_exp_full_type(&ft, &val_ft, &init_for_type, "initializer")?;
                self.emit_complex_value_to_offset(&vd_name, &ft, val, val_type, val_ft, 0)?;
                return Ok(());
            }
            if ft.is_vector() {
                let size = ft.byte_size_with(&self.struct_defs);
                if let Exp::ArrayInit(elems) = &init {
                    if let Some(constant) = self.vector_constant(elems, &ft) {
                        let value = self.read_vector(&constant)?;
                        self.emit(TackyInstr::CopyToOffset {
                            src: value,
                            dst_name: vd_name.clone(),
                            offset: 0,
                        });
                        return Ok(());
                    }
                }
                if matches!(init, Exp::ArrayInit(_)) || self.vector_register(&ft).is_none() {
                    self.zero_init_local(&vd_name, size);
                }
                if let Exp::ArrayInit(elems) = init {
                    let (elem_ft, elem_type, elem_size) = match &ft {
                        FullType::Vector { elem, .. } => (
                            elem.as_ref().clone(),
                            elem.to_ctype(),
                            elem.byte_size_with(&self.struct_defs),
                        ),
                        _ => (
                            FullType::Scalar(vd.var_type),
                            vd.var_type,
                            vd.var_type.size() as usize,
                        ),
                    };
                    for (index, elem_init) in elems.into_iter().enumerate() {
                        let (val, val_type) = self.emit_exp(elem_init.clone())?;
                        let val_ft = self.val_full_type(&val);
                        self.assert_assignable_exp_full_type(
                            &elem_ft,
                            &val_ft,
                            &elem_init,
                            "initializer",
                        )?;
                        let converted = self.convert_to(val, val_type, elem_type);
                        self.emit(TackyInstr::CopyToOffset {
                            src: converted,
                            dst_name: vd_name.clone(),
                            offset: Self::checked_offset(
                                0,
                                index.checked_mul(elem_size).ok_or_else(|| {
                                    "vector initializer offset is too large".to_string()
                                })?,
                                "vector initializer",
                            )?,
                        });
                    }
                    return Ok(());
                }
            }
            let (val, val_type) = self.emit_exp(init)?;
            let val_ft = self.val_full_type(&val);
            self.assert_assignable_exp_full_type(&ft, &val_ft, &init_for_type, "initializer")?;
            if ft.is_vector() {
                let size = ft.byte_size_with(&self.struct_defs);
                let src_addr = if let TackyVal::Var(ref src_name) = val {
                    if self.array_sizes.contains_key(src_name) {
                        let addr = self.fresh_tmp(CType::Pointer);
                        self.emit(TackyInstr::GetAddress {
                            src: val,
                            dst: addr.clone(),
                        });
                        addr
                    } else {
                        self.zero_init_local(&vd_name, size);
                        let converted = self.convert_to(val, val_type, ft.to_ctype());
                        self.emit(TackyInstr::CopyToOffset {
                            src: converted,
                            dst_name: vd_name.clone(),
                            offset: 0,
                        });
                        return Ok(());
                    }
                } else {
                    self.zero_init_local(&vd_name, size);
                    let converted = self.convert_to(val, val_type, ft.to_ctype());
                    self.emit(TackyInstr::CopyToOffset {
                        src: converted,
                        dst_name: vd_name.clone(),
                        offset: 0,
                    });
                    return Ok(());
                };
                self.emit_struct_copy_to(src_addr, &vd_name, size);
                return Ok(());
            }
            let val_conv = self.convert_to(val, val_type, vd.var_type);
            if vd.var_type == CType::Pointer {
                if let TackyVal::Var(ref src_name) = val_conv {
                    // Only propagate ptr_info if LHS doesn't have specific decl info
                    if vd.decl_full_type.is_none() {
                        if let Some(&info) = self.ptr_info.get(src_name) {
                            self.ptr_info.insert(vd_name.clone(), info);
                        }
                        if let Some(ft) = self.full_types.get(src_name).cloned() {
                            self.full_types.insert(vd_name.clone(), ft);
                        }
                    }
                }
            }
            self.emit(TackyInstr::Copy {
                src: val_conv,
                dst: TackyVal::Var(vd_name),
            });
        }
        Ok(())
    }

    pub(super) fn emit_block(&mut self, block: Block) -> TackyResult<()> {
        self.cleanup_scopes.push(Vec::new());
        let outer_vlas = self.vlas_in_scope.len();
        let result = self.emit_block_items(block);
        self.vlas_in_scope.truncate(outer_vlas);
        let has_cleanups = self.cleanup_scopes.last().is_some_and(|s| !s.is_empty());
        if result.is_ok() && has_cleanups {
            let depth = self.cleanup_scopes.len() - 1;
            self.emit_cleanup_calls(depth)?;
        }
        self.cleanup_scopes.pop();
        result
    }

    fn emit_block_items(&mut self, block: Block) -> TackyResult<()> {
        for item in block {
            match item {
                BlockItem::SourceLine(pos) => self.emit(TackyInstr::SourceLine(pos)),
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    let cleanup = vd.cleanup.clone().map(|f| (f, vd.name.clone()));
                    self.emit_var_decl(vd)?;
                    if let (Some(entry), Some(scope)) = (cleanup, self.cleanup_scopes.last_mut()) {
                        scope.push(entry);
                    }
                }
                BlockItem::Declaration(Declaration::FunDecl(fd)) => {
                    // Register function type for block-scope prototypes
                    self.function_symbols.insert(fd.name.clone());
                    let param_types: Vec<CType> = fd.params.iter().map(|(_, t, _)| *t).collect();
                    self.func_types.insert(
                        fd.name.clone(),
                        (fd.return_type, param_types, fd.return_ptr_info, fd.variadic),
                    );
                    if fd.old_style {
                        self.old_style_functions.insert(fd.name.clone());
                    } else {
                        self.old_style_functions.remove(&fd.name);
                    }
                    self.record_zero_fixed_variadic_function(&fd);
                    self.func_param_full_types
                        .insert(fd.name.clone(), fd.param_full_types.clone());
                    if let Some(ref rft) = fd.return_full_type {
                        self.func_full_types.insert(fd.name.clone(), rft.clone());
                    }
                    if fd.body.is_some() {
                        self.emit_nested_function(fd)?;
                    }
                }
                BlockItem::Declaration(Declaration::StructDecl(sd)) => {
                    if sd.members.is_empty() && self.struct_defs.contains_key(&sd.tag) {
                        continue;
                    }
                    if sd.is_union && sd.transparent_union {
                        if let Some(member) = sd.members.first() {
                            self.transparent_unions
                                .insert(sd.tag.clone(), member.member_full_type.clone());
                            self.transparent_union_members.insert(
                                sd.tag.clone(),
                                sd.members
                                    .iter()
                                    .map(|m| m.member_full_type.clone())
                                    .collect(),
                            );
                        }
                    }
                    let def = StructDef::from_declaration(&sd, &self.struct_defs)?;
                    self.struct_defs.insert(sd.tag.clone(), def);
                }
                BlockItem::Declaration(Declaration::TypedefDecl) => {}
                BlockItem::Statement(stmt) => self.emit_statement(stmt)?,
            }
        }
        Ok(())
    }

    pub(super) fn emit_nested_capture_updates(&mut self, function_name: &str) {
        let Some(captures) = self.nested_capture_slots.get(function_name).cloned() else {
            return;
        };
        for capture_slot in captures {
            self.ensure_current_capture_slot(&capture_slot.capture);
            let src = self
                .nested_capture_slots
                .get(&self.current_function)
                .and_then(|current_captures| {
                    current_captures.iter().find_map(|current_capture_slot| {
                        (current_capture_slot.capture == capture_slot.capture)
                            .then(|| TackyVal::Var(current_capture_slot.slot.clone()))
                    })
                });
            let src = if let Some(src) = src {
                src
            } else {
                let addr = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::GetAddress {
                    src: TackyVal::Var(capture_slot.capture),
                    dst: addr.clone(),
                });
                addr
            };
            self.emit(TackyInstr::Copy {
                src,
                dst: TackyVal::Var(capture_slot.slot),
            });
        }
    }

    pub(super) fn ensure_current_capture_slot(&mut self, capture: &str) {
        if self.current_function.is_empty() || self.current_function_locals.contains(capture) {
            return;
        }
        if self.file_scope_symbols.contains(capture) {
            return;
        }
        if self
            .nested_capture_slots
            .get(&self.current_function)
            .is_some_and(|captures| {
                captures
                    .iter()
                    .any(|capture_slot| capture_slot.capture == capture)
            })
        {
            return;
        }
        let Some(captured_ft) = self.full_types.get(capture).cloned() else {
            return;
        };
        let slot = format!(
            "__rnqcc_chain_{}_{}",
            self.current_function,
            capture.replace('.', "_")
        );
        let slot_ft = FullType::Pointer(Box::new(captured_ft));
        self.register_var(&slot, slot_ft);
        self.static_vars.push(TackyStaticVar {
            name: slot.clone(),
            global: false,
            thread_local: false,
            alignment: 8,
            init_values: vec![StaticInit::ZeroInit(8)],
            tentative: false,
        });
        self.nested_capture_slots
            .entry(self.current_function.clone())
            .or_default()
            .push(NestedCaptureSlot {
                capture: capture.to_string(),
                slot,
            });
    }

    pub(super) fn emit_nested_function(&mut self, mut fd: FunctionDeclaration) -> TackyResult<()> {
        let mut nested_labels = HashSet::new();
        if let Some(body) = fd.body.as_ref() {
            Self::collect_block_labels(body, &mut nested_labels);
        }
        let mut parent_label_envs = HashMap::new();
        if let Some(body) = fd.body.as_ref() {
            let parent_labels: HashSet<String> =
                self.current_nonlocal_label_envs.keys().cloned().collect();
            let parent_gotos = Self::collect_parent_label_gotos_stmt(
                &Statement::Block(body.clone()),
                &nested_labels,
                &parent_labels,
            );
            for label in parent_gotos {
                if let Some(env) = self.current_nonlocal_label_envs.get(&label) {
                    parent_label_envs.insert(label, env.clone());
                }
            }
        }
        if self.current_escaped_functions.contains(&fd.name) {
            if let Some(body) = fd.body.take() {
                fd.body = Some(Self::rewrite_parent_label_gotos_block(
                    body,
                    &nested_labels,
                    &self.current_label_bodies,
                ));
            }
        }
        let mut captures = self.collect_captures_for_nested(&fd);
        for env in parent_label_envs.values() {
            if !captures.iter().any(|capture| capture == env) {
                captures.push(env.clone());
            }
        }
        // Indexing a captured array needs the bounds in its type as well.
        let mut bounds = Vec::new();
        for ft in captures.iter().filter_map(|name| self.full_types.get(name)) {
            ft.collect_vla_bounds(&mut bounds);
        }
        for bound in bounds {
            if !captures.contains(&bound) {
                captures.push(bound);
            }
        }
        let mut capture_map = HashMap::new();
        let mut capture_slots = Vec::new();
        let mut parent_label_env_slots = HashMap::new();
        for capture in captures {
            let Some(captured_ft) = self.full_types.get(&capture).cloned() else {
                continue;
            };
            let slot = format!("__rnqcc_chain_{}_{}", fd.name, capture.replace('.', "_"));
            let slot_ft = FullType::Pointer(Box::new(captured_ft));
            self.register_var(&slot, slot_ft);
            self.static_vars.push(TackyStaticVar {
                name: slot.clone(),
                global: false,
                thread_local: false,
                alignment: 8,
                init_values: vec![StaticInit::ZeroInit(8)],
                tentative: false,
            });
            capture_slots.push(NestedCaptureSlot {
                capture: capture.clone(),
                slot: slot.clone(),
            });
            capture_map.insert(capture, slot);
        }
        for (label, env) in parent_label_envs {
            if let Some(slot) = capture_map.get(&env) {
                parent_label_env_slots.insert(label, slot.clone());
            }
        }
        self.nested_capture_slots
            .insert(fd.name.clone(), capture_slots);
        if let Some(body) = fd.body.take() {
            fd.body = Some(Self::rewrite_capture_block(body, &capture_map));
        }

        let saved_instructions = std::mem::take(&mut self.instructions);
        let saved_current = std::mem::take(&mut self.current_function);
        let saved_current_params = std::mem::take(&mut self.current_function_params);
        let saved_current_locals = std::mem::take(&mut self.current_function_locals);
        let saved_label_function = self.label_address_function.take();
        let saved_label_bodies = std::mem::take(&mut self.current_label_bodies);
        let saved_escaped_functions = std::mem::take(&mut self.current_escaped_functions);
        let saved_nonlocal_label_envs = std::mem::take(&mut self.current_nonlocal_label_envs);
        let saved_parent_label_env_slots = std::mem::replace(
            &mut self.current_parent_label_env_slots,
            parent_label_env_slots,
        );
        let saved_hidden_ret = self.hidden_ret_ptr.take();
        if !saved_current.is_empty() {
            self.label_address_function = Some(saved_current.clone());
        }
        if let Some(mut nested) = self.emit_function(fd)? {
            nested.global = false;
            self.nested_functions.push(nested);
        }
        self.instructions = saved_instructions;
        self.current_function = saved_current;
        self.current_function_params = saved_current_params;
        self.current_function_locals = saved_current_locals;
        self.label_address_function = saved_label_function;
        self.current_label_bodies = saved_label_bodies;
        self.current_escaped_functions = saved_escaped_functions;
        self.current_nonlocal_label_envs = saved_nonlocal_label_envs;
        self.current_parent_label_env_slots = saved_parent_label_env_slots;
        self.hidden_ret_ptr = saved_hidden_ret;
        Ok(())
    }

    pub(super) fn rewrite_parent_label_gotos_block(
        block: Block,
        local_labels: &HashSet<String>,
        parent_labels: &IndexMap<String, Statement>,
    ) -> Block {
        block
            .into_iter()
            .map(|item| match item {
                BlockItem::Statement(stmt) => BlockItem::Statement(
                    Self::rewrite_parent_label_gotos_stmt(stmt, local_labels, parent_labels),
                ),
                other => other,
            })
            .collect()
    }

    pub(super) fn rewrite_parent_label_gotos_stmt(
        stmt: Statement,
        local_labels: &HashSet<String>,
        parent_labels: &IndexMap<String, Statement>,
    ) -> Statement {
        match stmt {
            Statement::Goto(label) if !local_labels.contains(&label) => parent_labels
                .get(&label)
                .cloned()
                .unwrap_or(Statement::Goto(label)),
            Statement::If(cond, then_stmt, else_stmt) => Statement::If(
                cond,
                Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *then_stmt,
                    local_labels,
                    parent_labels,
                )),
                else_stmt.map(|stmt| {
                    Box::new(Self::rewrite_parent_label_gotos_stmt(
                        *stmt,
                        local_labels,
                        parent_labels,
                    ))
                }),
            ),
            Statement::Block(block) => Statement::Block(Self::rewrite_parent_label_gotos_block(
                block,
                local_labels,
                parent_labels,
            )),
            Statement::While {
                condition,
                body,
                label,
            } => Statement::While {
                condition,
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
                label,
            },
            Statement::DoWhile {
                body,
                condition,
                label,
            } => Statement::DoWhile {
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
                condition,
                label,
            },
            Statement::For {
                init,
                condition,
                post,
                body,
                label,
            } => Statement::For {
                init,
                condition,
                post,
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
                label,
            },
            Statement::Label(label, body) => Statement::Label(
                label,
                Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
            ),
            Statement::Switch {
                control,
                body,
                label,
                cases,
            } => Statement::Switch {
                control,
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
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
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
                label,
            },
            Statement::Default { body, label } => Statement::Default {
                body: Box::new(Self::rewrite_parent_label_gotos_stmt(
                    *body,
                    local_labels,
                    parent_labels,
                )),
                label,
            },
            other => other,
        }
    }

    pub(super) fn collect_captures_for_nested(&self, fd: &FunctionDeclaration) -> Vec<String> {
        let mut local_names: std::collections::HashSet<String> =
            fd.params.iter().map(|(name, _, _)| name.clone()).collect();
        if let Some(body) = fd.body.as_ref() {
            Self::collect_declared_names(body, &mut local_names);
        }
        let mut used = Vec::new();
        if let Some(body) = fd.body.as_ref() {
            Self::collect_used_vars_block(body, &mut used);
        }
        let mut captures: Vec<String> = used
            .iter()
            .filter(|name| {
                !local_names.contains(*name)
                    && self.full_types.contains_key(*name)
                    && !self.function_symbols.contains(*name)
            })
            .cloned()
            .collect();
        for name in used {
            if let Some(nested_captures) = self.nested_capture_slots.get(&name) {
                for capture_slot in nested_captures {
                    if !local_names.contains(&capture_slot.capture)
                        && self.full_types.contains_key(&capture_slot.capture)
                        && !captures
                            .iter()
                            .any(|existing| existing == &capture_slot.capture)
                    {
                        captures.push(capture_slot.capture.clone());
                    }
                }
            }
        }
        captures
    }

    pub(super) fn collect_declared_names(
        block: &Block,
        names: &mut std::collections::HashSet<String>,
    ) {
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    names.insert(vd.name.clone());
                }
                BlockItem::Declaration(Declaration::FunDecl(fd)) => {
                    names.insert(fd.name.clone());
                }
                BlockItem::Statement(stmt) => Self::collect_declared_names_stmt(stmt, names),
                _ => {}
            }
        }
    }

    pub(super) fn collect_declared_names_stmt(
        stmt: &Statement,
        names: &mut std::collections::HashSet<String>,
    ) {
        match stmt {
            Statement::Block(block) => Self::collect_declared_names(block, names),
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_declared_names_stmt(then_stmt, names);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_declared_names_stmt(else_stmt, names);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::Label(_, body)
            | Statement::Case { body, .. }
            | Statement::Default { body, .. }
            | Statement::Switch { body, .. } => Self::collect_declared_names_stmt(body, names),
            Statement::For { init, body, .. } => {
                if let ForInit::Declaration(vd) = init.as_ref() {
                    names.insert(vd.name.clone());
                }
                Self::collect_declared_names_stmt(body, names);
            }
            _ => {}
        }
    }

    pub(super) fn collect_used_vars_block(block: &Block, used: &mut Vec<String>) {
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    if let Some(init) = vd.init.as_ref() {
                        Self::collect_used_vars_exp(init, used);
                    }
                }
                BlockItem::Declaration(Declaration::FunDecl(_)) => {}
                BlockItem::Statement(stmt) => Self::collect_used_vars_stmt(stmt, used),
                _ => {}
            }
        }
    }

    pub(super) fn push_used_var(name: &str, used: &mut Vec<String>) {
        if !used.iter().any(|existing| existing == name) {
            used.push(name.to_string());
        }
    }

    /// Also records `&name` for a variable whose address is taken.
    pub(super) fn collect_used_vars_exp(exp: &Exp, used: &mut Vec<String>) {
        match exp {
            Exp::Var(name) => Self::push_used_var(name, used),
            Exp::Unary(UnaryOp::AddrOf, inner) if matches!(**inner, Exp::Var(_)) => {
                if let Exp::Var(name) = inner.as_ref() {
                    Self::push_used_var(name, used);
                    Self::push_used_var(&format!("&{name}"), used);
                }
            }
            Exp::Cast(_, _, inner)
            | Exp::AtomicOrdered(inner)
            | Exp::Unary(_, inner)
            | Exp::SizeOf(inner)
            | Exp::Dot(inner, _)
            | Exp::Arrow(inner, _) => Self::collect_used_vars_exp(inner, used),
            Exp::Binary(_, left, right)
            | Exp::Assign(left, right)
            | Exp::CompoundAssign(_, left, right)
            | Exp::Subscript(left, right)
            | Exp::Comma(left, right) => {
                Self::collect_used_vars_exp(left, used);
                Self::collect_used_vars_exp(right, used);
            }
            Exp::Conditional(a, b, c) => {
                Self::collect_used_vars_exp(a, used);
                Self::collect_used_vars_exp(b, used);
                Self::collect_used_vars_exp(c, used);
            }
            Exp::BuiltinExpect(value, hints) => {
                Self::collect_used_vars_exp(value, used);
                for hint in hints {
                    Self::collect_used_vars_exp(hint, used);
                }
            }
            Exp::FunctionCall(name, args) | Exp::ImplicitFunctionCall(name, args) => {
                Self::push_used_var(name, used);
                for arg in args {
                    Self::collect_used_vars_exp(arg, used);
                }
            }
            Exp::IndirectCall(callee, args) => {
                Self::collect_used_vars_exp(callee, used);
                for arg in args {
                    Self::collect_used_vars_exp(arg, used);
                }
            }
            Exp::ArrayInit(elems) => {
                for elem in elems {
                    Self::collect_used_vars_exp(elem, used);
                }
            }
            Exp::DesignatedInit(designators, value) => {
                for designator in designators {
                    match designator {
                        Designator::Index(index) => Self::collect_used_vars_exp(index, used),
                        Designator::IndexRange(start, end) => {
                            Self::collect_used_vars_exp(start, used);
                            Self::collect_used_vars_exp(end, used);
                        }
                        Designator::Field(_) => {}
                    }
                }
                Self::collect_used_vars_exp(value, used);
            }
            Exp::VaArg(ap, _) => Self::collect_used_vars_exp(ap, used),
            Exp::AtomicFetch { ptr, arg, .. } => {
                Self::collect_used_vars_exp(ptr, used);
                Self::collect_used_vars_exp(arg, used);
            }
            Exp::AtomicExchange { ptr, value } => {
                Self::collect_used_vars_exp(ptr, used);
                Self::collect_used_vars_exp(value, used);
            }
            Exp::AtomicCompareExchange {
                ptr,
                expected,
                desired,
            }
            | Exp::AtomicCompareSwap {
                ptr,
                expected,
                desired,
                ..
            } => {
                Self::collect_used_vars_exp(ptr, used);
                Self::collect_used_vars_exp(expected, used);
                Self::collect_used_vars_exp(desired, used);
            }
            Exp::StatementExpr(block, result, _) => {
                Self::collect_used_vars_block(block, used);
                if let Some(result) = result {
                    Self::collect_used_vars_exp(result, used);
                }
            }
            _ => {}
        }
    }

    pub(super) fn collect_used_vars_stmt(stmt: &Statement, used: &mut Vec<String>) {
        match stmt {
            Statement::Return(Some(exp))
            | Statement::Expression(exp)
            | Statement::IndirectGoto(exp) => {
                Self::collect_used_vars_exp(exp, used);
            }
            Statement::If(cond, then_stmt, else_stmt) => {
                Self::collect_used_vars_exp(cond, used);
                Self::collect_used_vars_stmt(then_stmt, used);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_used_vars_stmt(else_stmt, used);
                }
            }
            Statement::Block(block) => Self::collect_used_vars_block(block, used),
            Statement::While {
                condition, body, ..
            } => {
                Self::collect_used_vars_exp(condition, used);
                Self::collect_used_vars_stmt(body, used);
            }
            Statement::DoWhile {
                body, condition, ..
            } => {
                Self::collect_used_vars_stmt(body, used);
                Self::collect_used_vars_exp(condition, used);
            }
            Statement::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                match init.as_ref() {
                    ForInit::Declaration(vd) => {
                        if let Some(init) = vd.init.as_ref() {
                            Self::collect_used_vars_exp(init, used);
                        }
                    }
                    ForInit::Expression(Some(exp)) => Self::collect_used_vars_exp(exp, used),
                    ForInit::Expression(None) => {}
                }
                if let Some(condition) = condition {
                    Self::collect_used_vars_exp(condition, used);
                }
                if let Some(post) = post {
                    Self::collect_used_vars_exp(post, used);
                }
                Self::collect_used_vars_stmt(body, used);
            }
            Statement::Label(_, body)
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => Self::collect_used_vars_stmt(body, used),
            Statement::Switch { control, body, .. } => {
                Self::collect_used_vars_exp(control, used);
                Self::collect_used_vars_stmt(body, used);
            }
            Statement::InlineAsm(asm) => {
                for operand in asm.outputs.iter().chain(&asm.inputs) {
                    Self::collect_used_vars_exp(&operand.expr, used);
                }
            }
            _ => {}
        }
    }

    pub(super) fn rewrite_capture_block(
        block: Block,
        capture_map: &HashMap<String, String>,
    ) -> Block {
        block
            .into_iter()
            .map(|item| match item {
                BlockItem::Declaration(Declaration::VarDecl(mut vd)) => {
                    vd.init = vd
                        .init
                        .map(|init| Self::rewrite_capture_exp(init, capture_map));
                    BlockItem::Declaration(Declaration::VarDecl(vd))
                }
                BlockItem::Statement(stmt) => {
                    BlockItem::Statement(Self::rewrite_capture_stmt(stmt, capture_map))
                }
                other => other,
            })
            .collect()
    }

    pub(super) fn rewrite_capture_exp(exp: Exp, capture_map: &HashMap<String, String>) -> Exp {
        match exp {
            Exp::Var(name) => capture_map.get(&name).map_or(Exp::Var(name), |slot| {
                Exp::Unary(UnaryOp::Deref, Box::new(Exp::Var(slot.clone())))
            }),
            Exp::Cast(ct, ft, inner) => Exp::Cast(
                ct,
                ft,
                Box::new(Self::rewrite_capture_exp(*inner, capture_map)),
            ),
            Exp::AtomicOrdered(inner) => {
                Exp::AtomicOrdered(Box::new(Self::rewrite_capture_exp(*inner, capture_map)))
            }
            Exp::Unary(op, inner) => {
                Exp::Unary(op, Box::new(Self::rewrite_capture_exp(*inner, capture_map)))
            }
            Exp::Binary(op, left, right) => Exp::Binary(
                op,
                Box::new(Self::rewrite_capture_exp(*left, capture_map)),
                Box::new(Self::rewrite_capture_exp(*right, capture_map)),
            ),
            Exp::Assign(left, right) => Exp::Assign(
                Box::new(Self::rewrite_capture_exp(*left, capture_map)),
                Box::new(Self::rewrite_capture_exp(*right, capture_map)),
            ),
            Exp::CompoundAssign(op, left, right) => Exp::CompoundAssign(
                op,
                Box::new(Self::rewrite_capture_exp(*left, capture_map)),
                Box::new(Self::rewrite_capture_exp(*right, capture_map)),
            ),
            Exp::Conditional(a, b, c) => Exp::Conditional(
                Box::new(Self::rewrite_capture_exp(*a, capture_map)),
                Box::new(Self::rewrite_capture_exp(*b, capture_map)),
                Box::new(Self::rewrite_capture_exp(*c, capture_map)),
            ),
            Exp::BuiltinExpect(value, hints) => Exp::BuiltinExpect(
                Box::new(Self::rewrite_capture_exp(*value, capture_map)),
                hints
                    .into_iter()
                    .map(|arg| Self::rewrite_capture_exp(arg, capture_map))
                    .collect(),
            ),
            Exp::FunctionCall(name, args) => Exp::FunctionCall(
                name,
                args.into_iter()
                    .map(|arg| Self::rewrite_capture_exp(arg, capture_map))
                    .collect(),
            ),
            Exp::ImplicitFunctionCall(name, args) => Exp::ImplicitFunctionCall(
                name,
                args.into_iter()
                    .map(|arg| Self::rewrite_capture_exp(arg, capture_map))
                    .collect(),
            ),
            Exp::Subscript(a, b) => Exp::Subscript(
                Box::new(Self::rewrite_capture_exp(*a, capture_map)),
                Box::new(Self::rewrite_capture_exp(*b, capture_map)),
            ),
            Exp::ArrayInit(elems) => Exp::ArrayInit(
                elems
                    .into_iter()
                    .map(|elem| Self::rewrite_capture_exp(elem, capture_map))
                    .collect(),
            ),
            Exp::DesignatedInit(designators, value) => Exp::DesignatedInit(
                designators
                    .into_iter()
                    .map(|designator| match designator {
                        Designator::Index(index) => Designator::Index(Box::new(
                            Self::rewrite_capture_exp(*index, capture_map),
                        )),
                        Designator::IndexRange(start, end) => Designator::IndexRange(
                            Box::new(Self::rewrite_capture_exp(*start, capture_map)),
                            Box::new(Self::rewrite_capture_exp(*end, capture_map)),
                        ),
                        other => other,
                    })
                    .collect(),
                Box::new(Self::rewrite_capture_exp(*value, capture_map)),
            ),
            Exp::Dot(inner, member) => Exp::Dot(
                Box::new(Self::rewrite_capture_exp(*inner, capture_map)),
                member,
            ),
            Exp::Arrow(inner, member) => Exp::Arrow(
                Box::new(Self::rewrite_capture_exp(*inner, capture_map)),
                member,
            ),
            Exp::Comma(left, right) => Exp::Comma(
                Box::new(Self::rewrite_capture_exp(*left, capture_map)),
                Box::new(Self::rewrite_capture_exp(*right, capture_map)),
            ),
            Exp::StatementExpr(block, result, ft) => Exp::StatementExpr(
                Self::rewrite_capture_block(block, capture_map),
                result.map(|result| Box::new(Self::rewrite_capture_exp(*result, capture_map))),
                ft,
            ),
            Exp::IndirectCall(callee, args) => Exp::IndirectCall(
                Box::new(Self::rewrite_capture_exp(*callee, capture_map)),
                args.into_iter()
                    .map(|arg| Self::rewrite_capture_exp(arg, capture_map))
                    .collect(),
            ),
            Exp::SizeOf(inner) => {
                Exp::SizeOf(Box::new(Self::rewrite_capture_exp(*inner, capture_map)))
            }
            Exp::VaArg(ap, ft) => {
                Exp::VaArg(Box::new(Self::rewrite_capture_exp(*ap, capture_map)), ft)
            }
            Exp::AtomicFetch {
                op,
                ptr,
                arg,
                return_old,
            } => Exp::AtomicFetch {
                op,
                ptr: Box::new(Self::rewrite_capture_exp(*ptr, capture_map)),
                arg: Box::new(Self::rewrite_capture_exp(*arg, capture_map)),
                return_old,
            },
            Exp::AtomicExchange { ptr, value } => Exp::AtomicExchange {
                ptr: Box::new(Self::rewrite_capture_exp(*ptr, capture_map)),
                value: Box::new(Self::rewrite_capture_exp(*value, capture_map)),
            },
            Exp::AtomicCompareExchange {
                ptr,
                expected,
                desired,
            } => Exp::AtomicCompareExchange {
                ptr: Box::new(Self::rewrite_capture_exp(*ptr, capture_map)),
                expected: Box::new(Self::rewrite_capture_exp(*expected, capture_map)),
                desired: Box::new(Self::rewrite_capture_exp(*desired, capture_map)),
            },
            Exp::AtomicCompareSwap {
                ptr,
                expected,
                desired,
                return_old,
            } => Exp::AtomicCompareSwap {
                ptr: Box::new(Self::rewrite_capture_exp(*ptr, capture_map)),
                expected: Box::new(Self::rewrite_capture_exp(*expected, capture_map)),
                desired: Box::new(Self::rewrite_capture_exp(*desired, capture_map)),
                return_old,
            },
            other => other,
        }
    }

    pub(super) fn rewrite_capture_stmt(
        stmt: Statement,
        capture_map: &HashMap<String, String>,
    ) -> Statement {
        match stmt {
            Statement::Return(exp) => {
                Statement::Return(exp.map(|exp| Self::rewrite_capture_exp(exp, capture_map)))
            }
            Statement::Expression(exp) => {
                Statement::Expression(Self::rewrite_capture_exp(exp, capture_map))
            }
            Statement::IndirectGoto(exp) => {
                Statement::IndirectGoto(Self::rewrite_capture_exp(exp, capture_map))
            }
            Statement::If(cond, then_stmt, else_stmt) => Statement::If(
                Self::rewrite_capture_exp(cond, capture_map),
                Box::new(Self::rewrite_capture_stmt(*then_stmt, capture_map)),
                else_stmt.map(|stmt| Box::new(Self::rewrite_capture_stmt(*stmt, capture_map))),
            ),
            Statement::Block(block) => {
                Statement::Block(Self::rewrite_capture_block(block, capture_map))
            }
            Statement::While {
                condition,
                body,
                label,
            } => Statement::While {
                condition: Self::rewrite_capture_exp(condition, capture_map),
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                label,
            },
            Statement::DoWhile {
                body,
                condition,
                label,
            } => Statement::DoWhile {
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                condition: Self::rewrite_capture_exp(condition, capture_map),
                label,
            },
            Statement::For {
                init,
                condition,
                post,
                body,
                label,
            } => Statement::For {
                init: Box::new(match *init {
                    ForInit::Declaration(mut vd) => {
                        vd.init = vd
                            .init
                            .map(|init| Self::rewrite_capture_exp(init, capture_map));
                        ForInit::Declaration(vd)
                    }
                    ForInit::Expression(exp) => ForInit::Expression(
                        exp.map(|exp| Self::rewrite_capture_exp(exp, capture_map)),
                    ),
                }),
                condition: condition.map(|exp| Self::rewrite_capture_exp(exp, capture_map)),
                post: post.map(|exp| Self::rewrite_capture_exp(exp, capture_map)),
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                label,
            },
            Statement::Label(name, body) => Statement::Label(
                name,
                Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
            ),
            Statement::Switch {
                control,
                body,
                label,
                cases,
            } => Statement::Switch {
                control: Self::rewrite_capture_exp(control, capture_map),
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                label,
                cases,
            },
            Statement::Case {
                value,
                end_value,
                body,
                label,
            } => Statement::Case {
                value: Self::rewrite_capture_exp(value, capture_map),
                end_value: end_value
                    .map(|end_value| Self::rewrite_capture_exp(end_value, capture_map)),
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                label,
            },
            Statement::Default { body, label } => Statement::Default {
                body: Box::new(Self::rewrite_capture_stmt(*body, capture_map)),
                label,
            },
            Statement::InlineAsm(mut asm) => {
                for operand in asm.outputs.iter_mut().chain(&mut asm.inputs) {
                    let expr = std::mem::replace(&mut operand.expr, Exp::Constant(0));
                    operand.expr = Self::rewrite_capture_exp(expr, capture_map);
                }
                Statement::InlineAsm(asm)
            }
            other => other,
        }
    }

    pub(super) fn collect_statement_labels(stmt: &Statement, labels: &mut HashSet<String>) {
        match stmt {
            Statement::Label(name, body) => {
                labels.insert(name.clone());
                Self::collect_statement_labels(body, labels);
            }
            Statement::Block(block) => Self::collect_block_labels(block, labels),
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_statement_labels(then_stmt, labels);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_statement_labels(else_stmt, labels);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => Self::collect_statement_labels(body, labels),
            Statement::Return(_)
            | Statement::Expression(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::IndirectGoto(_)
            | Statement::Null
            | Statement::InlineAsm(_) => {}
        }
    }

    pub(super) fn collect_statement_label_bodies(
        stmt: &Statement,
        labels: &mut IndexMap<String, Statement>,
    ) {
        match stmt {
            Statement::Label(name, body) => {
                labels.insert(name.clone(), body.as_ref().clone());
                Self::collect_statement_label_bodies(body, labels);
            }
            Statement::Block(block) => Self::collect_block_label_bodies(block, labels),
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_statement_label_bodies(then_stmt, labels);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_statement_label_bodies(else_stmt, labels);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => Self::collect_statement_label_bodies(body, labels),
            Statement::Return(_)
            | Statement::Expression(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::IndirectGoto(_)
            | Statement::Null
            | Statement::InlineAsm(_) => {}
        }
    }

    /// Record the cleanup-scope depth at each label so a `goto` can run the
    /// cleanups of every scope it leaves.  The function body is emitted as the
    /// first cleanup scope, matching `emit_block`.
    pub(super) fn collect_label_cleanup_depths_block(
        block: &Block,
        depth: usize,
        depths: &mut HashMap<String, usize>,
    ) {
        for item in block {
            if let BlockItem::Statement(stmt) = item {
                Self::collect_label_cleanup_depths_stmt(stmt, depth, depths);
            }
        }
    }

    pub(super) fn collect_label_cleanup_depths_stmt(
        stmt: &Statement,
        depth: usize,
        depths: &mut HashMap<String, usize>,
    ) {
        match stmt {
            Statement::Label(name, body) => {
                depths.insert(name.clone(), depth);
                Self::collect_label_cleanup_depths_stmt(body, depth, depths);
            }
            Statement::Block(block) => {
                Self::collect_label_cleanup_depths_block(block, depth + 1, depths);
            }
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_label_cleanup_depths_stmt(then_stmt, depth, depths);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_label_cleanup_depths_stmt(else_stmt, depth, depths);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => {
                Self::collect_label_cleanup_depths_stmt(body, depth, depths);
            }
            Statement::Return(_)
            | Statement::Expression(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::IndirectGoto(_)
            | Statement::Null
            | Statement::InlineAsm(_) => {}
        }
    }

    pub(super) fn collect_block_labels(block: &Block, labels: &mut HashSet<String>) {
        for item in block {
            if let BlockItem::Statement(stmt) = item {
                Self::collect_statement_labels(stmt, labels);
            }
        }
    }

    pub(super) fn collect_block_label_bodies(
        block: &Block,
        labels: &mut IndexMap<String, Statement>,
    ) {
        for item in block {
            if let BlockItem::Statement(stmt) = item {
                Self::collect_statement_label_bodies(stmt, labels);
            }
        }
    }

    pub(super) fn collect_parent_label_gotos_stmt(
        stmt: &Statement,
        local_labels: &HashSet<String>,
        parent_labels: &HashSet<String>,
    ) -> HashSet<String> {
        let mut labels = HashSet::new();
        Self::collect_parent_label_gotos_stmt_into(stmt, local_labels, parent_labels, &mut labels);
        labels
    }

    pub(super) fn collect_parent_label_gotos_stmt_into(
        stmt: &Statement,
        local_labels: &HashSet<String>,
        parent_labels: &HashSet<String>,
        labels: &mut HashSet<String>,
    ) {
        match stmt {
            Statement::Goto(label)
                if !local_labels.contains(label) && parent_labels.contains(label) =>
            {
                labels.insert(label.clone());
            }
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_parent_label_gotos_stmt_into(
                    then_stmt,
                    local_labels,
                    parent_labels,
                    labels,
                );
                if let Some(else_stmt) = else_stmt {
                    Self::collect_parent_label_gotos_stmt_into(
                        else_stmt,
                        local_labels,
                        parent_labels,
                        labels,
                    );
                }
            }
            Statement::Block(block) => {
                for item in block {
                    if let BlockItem::Statement(stmt) = item {
                        Self::collect_parent_label_gotos_stmt_into(
                            stmt,
                            local_labels,
                            parent_labels,
                            labels,
                        );
                    }
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Label(_, body)
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => Self::collect_parent_label_gotos_stmt_into(
                body,
                local_labels,
                parent_labels,
                labels,
            ),
            Statement::Return(_)
            | Statement::Expression(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::IndirectGoto(_)
            | Statement::Null
            | Statement::InlineAsm(_) => {}
        }
    }

    pub(super) fn collect_nested_parent_label_gotos_block(
        block: &Block,
        parent_labels: &HashSet<String>,
    ) -> HashSet<String> {
        let mut labels = HashSet::new();
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::FunDecl(fd)) => {
                    if let Some(body) = fd.body.as_ref() {
                        let mut local_labels = HashSet::new();
                        Self::collect_block_labels(body, &mut local_labels);
                        labels.extend(Self::collect_parent_label_gotos_stmt(
                            &Statement::Block(body.clone()),
                            &local_labels,
                            parent_labels,
                        ));
                    }
                }
                BlockItem::Statement(stmt) => {
                    Self::collect_nested_parent_label_gotos_stmt(stmt, parent_labels, &mut labels);
                }
                _ => {}
            }
        }
        labels
    }

    pub(super) fn collect_nested_parent_label_gotos_stmt(
        stmt: &Statement,
        parent_labels: &HashSet<String>,
        labels: &mut HashSet<String>,
    ) {
        match stmt {
            Statement::Block(block) => {
                labels.extend(Self::collect_nested_parent_label_gotos_block(
                    block,
                    parent_labels,
                ));
            }
            Statement::If(_, then_stmt, else_stmt) => {
                Self::collect_nested_parent_label_gotos_stmt(then_stmt, parent_labels, labels);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_nested_parent_label_gotos_stmt(else_stmt, parent_labels, labels);
                }
            }
            Statement::While { body, .. }
            | Statement::DoWhile { body, .. }
            | Statement::For { body, .. }
            | Statement::Label(_, body)
            | Statement::Switch { body, .. }
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => {
                Self::collect_nested_parent_label_gotos_stmt(body, parent_labels, labels)
            }
            Statement::Return(_)
            | Statement::Expression(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::IndirectGoto(_)
            | Statement::Null
            | Statement::InlineAsm(_) => {}
        }
    }

    pub(super) fn collect_escaped_function_refs_exp(exp: &Exp, refs: &mut HashSet<String>) {
        match exp {
            Exp::Var(name) => {
                refs.insert(name.clone());
            }
            Exp::FunctionCall(_, args) | Exp::ImplicitFunctionCall(_, args) => {
                for arg in args {
                    Self::collect_escaped_function_refs_exp(arg, refs);
                }
            }
            Exp::Cast(_, _, inner)
            | Exp::AtomicOrdered(inner)
            | Exp::Unary(_, inner)
            | Exp::SizeOf(inner)
            | Exp::Dot(inner, _)
            | Exp::Arrow(inner, _) => Self::collect_escaped_function_refs_exp(inner, refs),
            Exp::Binary(_, left, right)
            | Exp::Assign(left, right)
            | Exp::CompoundAssign(_, left, right)
            | Exp::Subscript(left, right)
            | Exp::Comma(left, right) => {
                Self::collect_escaped_function_refs_exp(left, refs);
                Self::collect_escaped_function_refs_exp(right, refs);
            }
            Exp::Conditional(cond, then_exp, else_exp) => {
                Self::collect_escaped_function_refs_exp(cond, refs);
                Self::collect_escaped_function_refs_exp(then_exp, refs);
                Self::collect_escaped_function_refs_exp(else_exp, refs);
            }
            Exp::BuiltinExpect(value, hints) => {
                Self::collect_escaped_function_refs_exp(value, refs);
                for hint in hints {
                    Self::collect_escaped_function_refs_exp(hint, refs);
                }
            }
            Exp::ArrayInit(elems) => {
                for elem in elems {
                    Self::collect_escaped_function_refs_exp(elem, refs);
                }
            }
            Exp::DesignatedInit(_, value) => Self::collect_escaped_function_refs_exp(value, refs),
            Exp::StatementExpr(block, tail, _) => {
                Self::collect_escaped_function_refs_block(block, refs);
                if let Some(tail) = tail {
                    Self::collect_escaped_function_refs_exp(tail, refs);
                }
            }
            Exp::IndirectCall(callee, args) => {
                Self::collect_escaped_function_refs_exp(callee, refs);
                for arg in args {
                    Self::collect_escaped_function_refs_exp(arg, refs);
                }
            }
            Exp::VaArg(ap, _) => Self::collect_escaped_function_refs_exp(ap, refs),
            Exp::AtomicFetch { ptr, arg, .. } => {
                Self::collect_escaped_function_refs_exp(ptr, refs);
                Self::collect_escaped_function_refs_exp(arg, refs);
            }
            Exp::AtomicExchange { ptr, value } => {
                Self::collect_escaped_function_refs_exp(ptr, refs);
                Self::collect_escaped_function_refs_exp(value, refs);
            }
            Exp::AtomicCompareExchange {
                ptr,
                expected,
                desired,
            }
            | Exp::AtomicCompareSwap {
                ptr,
                expected,
                desired,
                ..
            } => {
                Self::collect_escaped_function_refs_exp(ptr, refs);
                Self::collect_escaped_function_refs_exp(expected, refs);
                Self::collect_escaped_function_refs_exp(desired, refs);
            }
            Exp::Constant(_)
            | Exp::LongConstant(_)
            | Exp::Int128Constant(_)
            | Exp::UIntConstant(_)
            | Exp::ULongConstant(_)
            | Exp::UInt128Constant(_)
            | Exp::DoubleConstant(_)
            | Exp::LongDoubleConstant(_)
            | Exp::ImaginaryIntConstant(_)
            | Exp::ImaginaryConstant(_)
            | Exp::StringLiteral(_)
            | Exp::WideStringLiteral(_)
            | Exp::Utf16StringLiteral(_)
            | Exp::Utf32StringLiteral(_)
            | Exp::LabelAddress(_)
            | Exp::SizeOfType(_, _)
            | Exp::AlignOfType(_)
            | Exp::Unreachable
            | Exp::AtomicFence => {}
        }
    }

    pub(super) fn collect_escaped_function_refs_stmt(stmt: &Statement, refs: &mut HashSet<String>) {
        match stmt {
            Statement::InlineAsm(asm) => {
                for operand in asm.outputs.iter().chain(&asm.inputs) {
                    Self::collect_escaped_function_refs_exp(&operand.expr, refs);
                }
            }
            Statement::Return(Some(exp))
            | Statement::Expression(exp)
            | Statement::IndirectGoto(exp) => Self::collect_escaped_function_refs_exp(exp, refs),
            Statement::Return(None)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Goto(_)
            | Statement::Null => {}
            Statement::If(cond, then_stmt, else_stmt) => {
                Self::collect_escaped_function_refs_exp(cond, refs);
                Self::collect_escaped_function_refs_stmt(then_stmt, refs);
                if let Some(else_stmt) = else_stmt {
                    Self::collect_escaped_function_refs_stmt(else_stmt, refs);
                }
            }
            Statement::Block(block) => Self::collect_escaped_function_refs_block(block, refs),
            Statement::While {
                condition, body, ..
            }
            | Statement::DoWhile {
                condition, body, ..
            } => {
                Self::collect_escaped_function_refs_exp(condition, refs);
                Self::collect_escaped_function_refs_stmt(body, refs);
            }
            Statement::For {
                init,
                condition,
                post,
                body,
                ..
            } => {
                if let ForInit::Expression(Some(exp)) = init.as_ref() {
                    Self::collect_escaped_function_refs_exp(exp, refs);
                }
                if let Some(condition) = condition {
                    Self::collect_escaped_function_refs_exp(condition, refs);
                }
                if let Some(post) = post {
                    Self::collect_escaped_function_refs_exp(post, refs);
                }
                Self::collect_escaped_function_refs_stmt(body, refs);
            }
            Statement::Label(_, body)
            | Statement::Case { body, .. }
            | Statement::Default { body, .. } => {
                Self::collect_escaped_function_refs_stmt(body, refs)
            }
            Statement::Switch { control, body, .. } => {
                Self::collect_escaped_function_refs_exp(control, refs);
                Self::collect_escaped_function_refs_stmt(body, refs);
            }
        }
    }

    pub(super) fn collect_escaped_function_refs_block(block: &Block, refs: &mut HashSet<String>) {
        for item in block {
            match item {
                BlockItem::Declaration(Declaration::VarDecl(vd)) => {
                    if let Some(init) = vd.init.as_ref() {
                        Self::collect_escaped_function_refs_exp(init, refs);
                    }
                }
                BlockItem::Statement(stmt) => Self::collect_escaped_function_refs_stmt(stmt, refs),
                _ => {}
            }
        }
    }

    pub(super) fn jump_env_full_type() -> FullType {
        FullType::Array {
            elem: Box::new(FullType::Scalar(CType::Char)),
            size: 24,
        }
    }

    pub(super) fn prepare_nonlocal_label_envs(
        &mut self,
        labels: &HashSet<String>,
    ) -> HashMap<String, String> {
        let mut envs = HashMap::new();
        let mut sorted_labels: Vec<_> = labels.iter().cloned().collect();
        sorted_labels.sort();
        for label in sorted_labels {
            let env = format!(
                "__rnqcc_nonlocal_label_env_{}_{}",
                self.current_function,
                label.replace('.', "_")
            );
            self.register_var(&env, Self::jump_env_full_type());
            self.current_function_locals.insert(env.clone());
            envs.insert(label, env);
        }
        envs
    }

    pub(super) fn emit_nonlocal_label_env_setup(&mut self) {
        let mut envs: Vec<_> = self
            .current_nonlocal_label_envs
            .iter()
            .map(|(label, env)| (label.clone(), env.clone()))
            .collect();
        envs.sort_by(|left, right| left.0.cmp(&right.0));
        for (label, env) in envs {
            let buf = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(env),
                dst: buf.clone(),
            });
            let jumped = self.fresh_tmp(CType::Int);
            let resume_label = self.fresh_label("nonlocal_label_resume");
            let end_label = self.fresh_label("nonlocal_label_setjmp_end");
            self.emit(TackyInstr::BuiltinSetjmp {
                buf,
                dst: jumped.clone(),
                label: resume_label,
                end_label,
            });
            let normal_label = self.fresh_label("nonlocal_label_normal");
            self.emit(TackyInstr::JumpIfZero(jumped, normal_label.clone()));
            self.emit(TackyInstr::Jump(format!(
                "label.{}.{}",
                self.current_function, label
            )));
            self.emit(TackyInstr::Label(normal_label));
        }
    }

    pub(super) fn emit_function(
        &mut self,
        func: FunctionDeclaration,
    ) -> TackyResult<Option<TackyFunction>> {
        // Nested functions are emitted while their parent is in progress.
        let saved_dynamic_alloca_head = self.dynamic_alloca_head.take();
        let saved_dynamic_vla_head = self.dynamic_vla_head.take();
        let saved_vla_stack_base = self.vla_stack_base.take();
        let saved_vlas_in_scope = std::mem::take(&mut self.vlas_in_scope);
        self.function_symbols.insert(func.name.clone());
        let param_types: Vec<CType> = func.params.iter().map(|(_, t, _)| *t).collect();
        self.func_types.insert(
            func.name.clone(),
            (
                func.return_type,
                param_types,
                func.return_ptr_info,
                func.variadic,
            ),
        );
        if func.old_style {
            self.old_style_functions.insert(func.name.clone());
        } else {
            self.old_style_functions.remove(&func.name);
        }
        self.record_zero_fixed_variadic_function(&func);
        self.func_param_full_types
            .insert(func.name.clone(), func.param_full_types.clone());
        if let Some(ref rft) = func.return_full_type {
            self.func_full_types.insert(func.name.clone(), rft.clone());
        }

        let Some(body) = func.body else {
            return Ok(None);
        };
        let (body, aligned_locals) = self.replace_aligned_locals(body);

        self.current_function = func.name.clone();
        self.current_function_params = func
            .params
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect();
        self.current_function_locals = self.current_function_params.iter().cloned().collect();
        Self::collect_declared_names(&body, &mut self.current_function_locals);
        self.instructions.clear();
        let mut local_labels = HashSet::new();
        Self::collect_block_labels(&body, &mut local_labels);
        let saved_function_has_labels =
            std::mem::replace(&mut self.function_has_labels, !local_labels.is_empty());
        let saved_loop_nesting = std::mem::take(&mut self.loop_nesting);
        let nonlocal_label_targets =
            Self::collect_nested_parent_label_gotos_block(&body, &local_labels);
        let nonlocal_label_envs = self.prepare_nonlocal_label_envs(&nonlocal_label_targets);
        let saved_nonlocal_label_envs =
            std::mem::replace(&mut self.current_nonlocal_label_envs, nonlocal_label_envs);
        let saved_label_bodies = std::mem::take(&mut self.current_label_bodies);
        Self::collect_block_label_bodies(&body, &mut self.current_label_bodies);
        let saved_escaped_functions = std::mem::take(&mut self.current_escaped_functions);
        Self::collect_escaped_function_refs_block(&body, &mut self.current_escaped_functions);
        self.label_cleanup_depth.clear();
        Self::collect_label_cleanup_depths_block(&body, 1, &mut self.label_cleanup_depth);
        self.local_label_stack.push(local_labels);
        let saved_deprecated_vars = std::mem::take(&mut self.deprecated_vars);
        let saved_warned_deprecated_vars = std::mem::take(&mut self.warned_deprecated_vars);
        self.deprecated_vars.extend(
            func.deprecated_params
                .iter()
                .map(|param| (param.name.clone(), param.message.clone())),
        );

        // Check if return type requires hidden pointer
        self.wide_registers = self.wide_default;
        let ret_needs_hidden_ptr = func
            .return_full_type
            .as_ref()
            .is_some_and(|ret_ft| self.return_requires_hidden_pointer(ret_ft));
        self.hidden_ret_ptr = if ret_needs_hidden_ptr {
            let name = format!("__ret_ptr_{}", func.name);
            self.var_types.insert(name.clone(), CType::Pointer);
            self.symbol_types.insert(name.clone(), CType::Pointer);
            Some(name)
        } else {
            None
        };
        let hidden_ret_ptr_name = self.hidden_ret_ptr.clone();
        let return_hfa = match &func.return_full_type {
            Some(FullType::Struct(tag)) => self
                .struct_defs
                .get(tag)
                .and_then(|def| def.hfa_layout_with(&self.struct_defs)),
            Some(ft) if ft.is_complex() && ft.to_ctype().is_floating() => Some(HfaLayout {
                elem: ft.to_ctype(),
                count: 2,
            }),
            _ => None,
        };

        // Register params — decompose struct params into eightbytes
        let mut tacky_params = Vec::new();
        let mut stack_params = std::collections::HashSet::new();
        let mut memory_param_blocks = Vec::new();
        let mut struct_param_groups: Vec<(usize, usize, Vec<bool>)> = Vec::new();
        let mut hfa_param_groups: Vec<(usize, usize, CType, usize)> = Vec::new();
        let mut hfa_param_fixups: Vec<(String, Vec<(String, i64)>)> = Vec::new();
        let mut indirect_param_fixups: Vec<(String, String, usize)> = Vec::new();
        if let Some(ref ret_ptr) = hidden_ret_ptr_name {
            tacky_params.push(ret_ptr.clone());
        }
        let mut struct_param_fixups: Vec<(String, String, StructDef)> = Vec::new(); // (original_name, tag, def)
        for (i, (name, ptype, pi)) in func.params.iter().enumerate() {
            if func.volatile_params.contains(&i) {
                if *ptype == CType::Pointer {
                    self.volatile_pointers.insert(name.clone());
                } else if *ptype != CType::Struct {
                    self.volatile_objects.insert(name.clone());
                }
            }
            let ft = if i < func.param_full_types.len() {
                func.param_full_types[i].clone()
            } else {
                FullType::from_decl(*ptype, *pi, &None)
            };
            let abi_ft = match self.complex_abi_struct_tag(&ft) {
                Some(tag) => FullType::Struct(tag),
                None => ft.clone(),
            };
            if let FullType::Struct(ref tag) = abi_ft {
                if let Some(def) = self.struct_defs.get(tag).cloned() {
                    let classes = self.classify_struct_abi(&def);
                    let hfa_fields = if self.target.arch == Arch::AArch64 {
                        def.hfa_fields_with(&self.struct_defs)
                    } else {
                        None
                    };
                    let is_hfa_param = hfa_fields.is_some();
                    if let Some(fields) = hfa_fields {
                        // AAPCS64: pass each HFA member in its own SIMD/FP
                        // register, so decompose the struct into member-typed
                        // params and reassemble them afterwards.
                        let group_start = tacky_params.len();
                        let hfa_elem = fields[0].1;
                        let mut fixups = Vec::with_capacity(fields.len());
                        for (member_index, (offset, member_type)) in fields.into_iter().enumerate()
                        {
                            let param_name = format!("{}_hfa{}", name, member_index);
                            self.var_types.insert(param_name.clone(), member_type);
                            self.symbol_types.insert(param_name.clone(), member_type);
                            tacky_params.push(param_name.clone());
                            let offset = i64::try_from(offset).map_err(|_| {
                                "aggregate parameter offset is too large".to_string()
                            })?;
                            fixups.push((param_name, offset));
                        }
                        let count = fixups.len();
                        struct_param_groups.push((group_start, count, vec![true; count]));
                        hfa_param_groups.push((group_start, count, hfa_elem, count));
                        hfa_param_fixups.push((name.clone(), fixups));
                    } else if self.target.arch == Arch::AArch64 && def.size > 16 {
                        let param_name = format!("{}_indirect", name);
                        self.var_types.insert(param_name.clone(), CType::Pointer);
                        self.symbol_types.insert(param_name.clone(), CType::Pointer);
                        tacky_params.push(param_name.clone());
                        indirect_param_fixups.push((name.clone(), param_name, def.size));
                    } else if classes.len() == 1 && classes[0] == ParamClass::Memory {
                        let param_name = format!("{}_mem", name);
                        let param_idx = tacky_params.len();
                        self.var_types.insert(param_name.clone(), CType::Pointer);
                        self.symbol_types.insert(param_name.clone(), CType::Pointer);
                        tacky_params.push(param_name.clone());
                        stack_params.insert(param_name);
                        memory_param_blocks.push((param_idx, name.clone(), def.size));
                    } else {
                        // Decompose into eightbyte params
                        let group_start = tacky_params.len();
                        let is_sse_vec: Vec<bool> =
                            classes.iter().map(|c| *c == ParamClass::Sse).collect();
                        for (eb_idx, class) in classes.iter().enumerate() {
                            let param_name = format!("{}_eb{}", name, eb_idx);
                            let param_type = match class {
                                ParamClass::Sse => CType::Double,
                                _ => CType::Long, // eightbytes always use full 64-bit register
                            };
                            self.var_types.insert(param_name.clone(), param_type);
                            self.symbol_types.insert(param_name.clone(), param_type);
                            tacky_params.push(param_name);
                        }
                        if !classes.is_empty() {
                            // Reaches the callee's layout of stack arguments.
                            if def.alignment >= 16 {
                                self.symbol_alignments
                                    .insert(tacky_params[group_start].clone(), 16);
                            }
                            struct_param_groups.push((group_start, classes.len(), is_sse_vec));
                        }
                    }
                    // Register the original struct var — allocate enough for eightbyte storage
                    let classes = self.classify_struct_abi(&def);
                    let alloc_size = std::cmp::max(def.size, classes.len() * 8);
                    if !is_hfa_param {
                        struct_param_fixups.push((name.clone(), tag.clone(), def));
                    }
                    self.register_var(name, ft.clone());
                    self.array_sizes.insert(name.clone(), alloc_size);
                    continue;
                }
            }
            if self.vector_requires_memory_abi(&ft) {
                let param_name = format!("{}_mem", name);
                let param_idx = tacky_params.len();
                self.var_types.insert(param_name.clone(), CType::Pointer);
                self.symbol_types.insert(param_name.clone(), CType::Pointer);
                tacky_params.push(param_name.clone());
                stack_params.insert(param_name);
                memory_param_blocks.push((
                    param_idx,
                    name.clone(),
                    ft.byte_size_with(&self.struct_defs),
                ));
                self.register_var(name, ft);
                continue;
            }

            let storage_type = self.storage_ctype_for_full(&ft);
            self.var_types.insert(name.clone(), storage_type);
            self.symbol_types.insert(name.clone(), storage_type);
            if let Some(info) = pi {
                self.ptr_info.insert(name.clone(), *info);
            }
            if ft.is_vector() {
                self.array_sizes
                    .insert(name.clone(), ft.byte_size_with(&self.struct_defs));
            }
            self.full_types.insert(name.clone(), ft);
            tacky_params.push(name.clone());
        }

        // Reassemble struct params from eightbytes
        for (name, _tag, def) in &struct_param_fixups {
            let classes = self.classify_struct_abi(def);
            if classes.len() == 1 && classes[0] == ParamClass::Memory {
                continue;
            }
            let num_ebs = if classes.len() == 1 && classes[0] == ParamClass::Memory {
                def.size.div_ceil(8)
            } else {
                classes.len()
            };
            for eb_idx in 0..num_ebs {
                let param_name = format!("{}_eb{}", name, eb_idx);
                let eb_offset = i64::try_from(
                    eb_idx
                        .checked_mul(8)
                        .ok_or_else(|| "aggregate return offset is too large".to_string())?,
                )
                .map_err(|_| "aggregate return offset is too large".to_string())?;
                self.emit(TackyInstr::CopyToOffset {
                    src: TackyVal::Var(param_name),
                    dst_name: name.clone(),
                    offset: eb_offset,
                });
            }
        }

        // Copy indirectly passed parameters into their local parameter objects.
        for (name, pointer, size) in &indirect_param_fixups {
            self.emit_struct_copy_to(TackyVal::Var(pointer.clone()), name, *size);
        }

        // Reassemble AArch64 HFA params from their per-member registers.
        for (name, members) in &hfa_param_fixups {
            for (param_name, offset) in members {
                self.emit(TackyInstr::CopyToOffset {
                    src: TackyVal::Var(param_name.clone()),
                    dst_name: name.clone(),
                    offset: *offset,
                });
            }
        }

        self.emit_nonlocal_label_env_setup();
        self.emit_aligned_locals(aligned_locals)?;
        let emit_result = self.emit_block(body);
        self.local_label_stack.pop();
        self.current_label_bodies = saved_label_bodies;
        self.current_escaped_functions = saved_escaped_functions;
        self.current_nonlocal_label_envs = saved_nonlocal_label_envs;
        self.deprecated_vars = saved_deprecated_vars;
        self.warned_deprecated_vars = saved_warned_deprecated_vars;
        emit_result?;
        self.emit(TackyInstr::Return(TackyVal::Constant(0)));
        let heads = [
            self.dynamic_alloca_head.take(),
            self.dynamic_vla_head.take(),
        ];
        for head in heads.into_iter().flatten() {
            let body = std::mem::take(&mut self.instructions);
            self.emit(TackyInstr::Copy {
                src: TackyVal::Constant(0),
                dst: TackyVal::Var(head.clone()),
            });
            for instr in body {
                if matches!(instr, TackyInstr::Return(_)) {
                    self.release_dynamic_allocas(&head, TackyVal::Constant(0))?;
                }
                self.instructions.push(instr);
            }
        }
        self.finish_vla_stack();
        self.dynamic_alloca_head = saved_dynamic_alloca_head;
        self.dynamic_vla_head = saved_dynamic_vla_head;
        self.vla_stack_base = saved_vla_stack_base;
        self.vlas_in_scope = saved_vlas_in_scope;
        self.function_has_labels = saved_function_has_labels;
        self.loop_nesting = saved_loop_nesting;
        self.apply_function_instrumentation(func.no_instrument_function);

        Ok(Some(TackyFunction {
            name: func.name,
            return_type: func.return_type,
            params: tacky_params,
            global: true, // overridden by linkage map in generate()
            body: std::mem::take(&mut self.instructions),
            stack_params,
            memory_param_blocks,
            struct_param_groups,
            hfa_param_groups,
            return_hfa,
            variadic: func.variadic,
            hidden_return: ret_needs_hidden_ptr,
        }))
    }
}

/// Error for a static initializer that is not a constant expression, quoting
/// a bounded rendering of the expression to locate it.
pub(super) fn non_constant_static_initializer(exp: &Exp) -> String {
    let mut rendered = format!("{exp:?}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if rendered.len() > 160 {
        let mut cut = 160;
        while !rendered.is_char_boundary(cut) {
            cut -= 1;
        }
        rendered.truncate(cut);
        rendered.push_str("...");
    }
    format!("Static variable initializer must be a constant (found {rendered})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn designator_index_evaluation_rejects_overflow() {
        let max = Exp::LongConstant(i64::MAX);
        let one = Exp::LongConstant(1);
        assert_eq!(TackyGen::eval_designator_index(&max), Some(i64::MAX));
        assert_eq!(
            TackyGen::eval_designator_index(&Exp::Binary(
                BinaryOp::Add,
                Box::new(max.clone()),
                Box::new(one.clone()),
            )),
            None
        );
        assert_eq!(
            TackyGen::eval_designator_index(&Exp::Unary(
                UnaryOp::Negate,
                Box::new(Exp::LongConstant(i64::MIN)),
            )),
            None
        );
        assert_eq!(
            TackyGen::eval_designator_index(&Exp::Binary(
                BinaryOp::Div,
                Box::new(Exp::LongConstant(i64::MIN)),
                Box::new(Exp::LongConstant(-1)),
            )),
            None
        );
    }

    #[test]
    fn designator_index_evaluation_short_circuits_logical_operators() {
        let zero = Exp::LongConstant(0);
        let one = Exp::LongConstant(1);
        let divide_by_zero =
            Exp::Binary(BinaryOp::Div, Box::new(one.clone()), Box::new(zero.clone()));

        assert_eq!(
            TackyGen::eval_designator_index(&Exp::Binary(
                BinaryOp::LogicalAnd,
                Box::new(zero.clone()),
                Box::new(divide_by_zero.clone()),
            )),
            Some(0)
        );
        assert_eq!(
            TackyGen::eval_designator_index(&Exp::Binary(
                BinaryOp::LogicalOr,
                Box::new(one),
                Box::new(divide_by_zero),
            )),
            Some(1)
        );
    }
}
