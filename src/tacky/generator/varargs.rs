//! AAPCS64 variadic arguments. Each va_list owns its register offsets and
//! stack cursor, even when copied or passed by value to another function.
use super::*;

impl TackyGen {
    pub(super) fn va_address(&mut self, exp: Exp) -> TackyResult<TackyVal> {
        Ok(self.emit_exp(Exp::Unary(UnaryOp::AddrOf, Box::new(exp)))?.0)
    }

    fn va_binary(&mut self, op: TackyBinaryOp, left: TackyVal, right: i64, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Binary {
            op,
            left,
            right: TackyVal::Constant(right),
            dst: dst.clone(),
        });
        dst
    }

    fn va_load(&mut self, ptr: TackyVal, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Load {
            src_ptr: ptr,
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn aapcs_va_arg(&mut self, ap: Exp, ft: FullType) -> TackyResult<(TackyVal, CType)> {
        use TackyBinaryOp as Op;
        let ap = self.va_address(ap)?;
        let ty = ft.to_ctype();
        let size = ft.byte_size_with(&self.struct_defs);
        let hfa = if let FullType::Struct(tag) = &ft {
            self.struct_defs
                .get(tag)
                .and_then(|d| d.hfa_layout_with(&self.struct_defs))
        } else {
            None
        };
        let fp = ty.is_floating() || hfa.is_some();
        let indirect = !fp && size > 16;
        let align = if indirect {
            8
        } else {
            ft.alignment_with(&self.struct_defs).min(16)
        };
        let bytes = if indirect { 8 } else { size.div_ceil(8) * 8 };
        let reg_bytes = if fp {
            16 * hfa.map_or(1, |h| h.count)
        } else {
            bytes
        };
        let stack = self.fresh_label("va_stack");
        let done = self.fresh_label("va_done");
        let offs_ptr = self.va_binary(
            Op::Add,
            ap.clone(),
            if fp { 28 } else { 24 },
            CType::Pointer,
        );
        let mut offs = self.va_load(offs_ptr.clone(), CType::Int);
        let exhausted = self.va_binary(Op::GreaterEqual, offs.clone(), 0, CType::Int);
        self.emit(TackyInstr::JumpIfNotZero(exhausted, stack.clone()));
        if !fp && align > 8 {
            let rounded = self.va_binary(Op::Add, offs, 15, CType::Int);
            offs = self.va_binary(Op::BitwiseAnd, rounded, -16, CType::Int);
        }
        let next = self.va_binary(Op::Add, offs.clone(), reg_bytes as i64, CType::Int);
        self.emit(TackyInstr::Store {
            src: next.clone(),
            dst_ptr: offs_ptr,
        });
        let overflow = self.va_binary(Op::GreaterThan, next, 0, CType::Int);
        self.emit(TackyInstr::JumpIfNotZero(overflow, stack.clone()));
        let top = self.va_binary(Op::Add, ap.clone(), if fp { 16 } else { 8 }, CType::Pointer);
        let base = self.va_load(top, CType::Pointer);
        let index = self.convert_to(offs, CType::Int, CType::Long);
        let slot = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::AddPtr {
            ptr: base,
            index,
            scale: 1,
            dst: slot.clone(),
        });
        let dst = self.fresh_tmp_full(&ft);
        if let Some(layout) = hfa {
            // SIMD save slots are 16 bytes apart. Pack them into the result.
            let TackyVal::Var(name) = &dst else {
                unreachable!()
            };
            for i in 0..layout.count {
                let src = self.va_binary(Op::Add, slot.clone(), (i * 16) as i64, CType::Pointer);
                let value = self.va_load(src, layout.elem);
                self.emit(TackyInstr::CopyToOffset {
                    src: value,
                    dst_name: name.clone(),
                    offset: (i * layout.elem_size()) as i64,
                });
            }
        }
        self.emit(TackyInstr::Jump(done.clone()));
        self.emit(TackyInstr::Label(stack));
        let cursor = self.va_load(ap.clone(), CType::Pointer);
        let ptr = self.emit_aligned_pointer(cursor, align);
        self.emit(TackyInstr::Copy {
            src: ptr.clone(),
            dst: slot.clone(),
        });
        let next = self.va_binary(Op::Add, ptr, bytes as i64, CType::Pointer);
        self.emit(TackyInstr::Store {
            src: next,
            dst_ptr: ap,
        });
        if hfa.is_none() {
            self.emit(TackyInstr::Label(done.clone()));
        }
        let value = if indirect {
            self.va_load(slot, CType::Pointer)
        } else {
            slot
        };
        if ty == CType::Struct {
            if let TackyVal::Var(ref name) = dst {
                self.emit_struct_copy_to(value, name, size);
            }
        } else {
            self.emit(TackyInstr::Load {
                src_ptr: value,
                dst: dst.clone(),
            });
        }
        if hfa.is_some() {
            self.emit(TackyInstr::Label(done));
        }
        Ok((dst, ty))
    }
}
