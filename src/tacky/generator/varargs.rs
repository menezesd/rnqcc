//! SysV AMD64 and AAPCS64 variadic argument lowering.
use super::*;

impl TackyGen {
    pub(super) fn va_address(&mut self, exp: Exp) -> TackyResult<TackyVal> {
        if self.target.arch == Arch::X86_64 {
            return Ok(self.emit_exp(exp)?.0);
        }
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
            volatile: false,
            src_ptr: ptr,
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn emit_va_arg(&mut self, ap: Exp, ft: FullType) -> TackyResult<(TackyVal, CType)> {
        // Retain the complete requested type through name resolution, including
        // scoped struct tags, pointer depth and the shape of a vector.
        let ft = match ft {
            FullType::Scalar(CType::Float) => FullType::Scalar(CType::Double),
            other => other,
        };
        if self.target.arch == Arch::X86_64 {
            return self.sysv_va_arg(ap, ft);
        }
        if self.target == Target::aarch64_linux() {
            return self.aapcs_va_arg(ap, ft);
        }

        // i386, RISC-V and Darwin arm64 use a moving argument cursor.
        let slot = if self.target.arch.is_ilp32() { 4 } else { 8 };
        let size = ft.byte_size_with(&self.struct_defs);
        let indirect = slot == 8
            && size > 16
            && match &ft {
                FullType::Struct(_) if self.target.arch == Arch::Riscv64 => true,
                FullType::Struct(tag) => self
                    .struct_defs
                    .get(tag)
                    .is_some_and(|def| def.hfa_fields_with(&self.struct_defs).is_none()),
                _ => ft.is_vector(),
            };
        let (cursor, dest) = match &ap {
            Exp::Var(name) => (self.emit_exp(ap.clone())?.0, TackyVal::Var(name.clone())),
            _ => {
                let Some((addr, _, _)) = self.scalar_lvalue_address(ap.clone())? else {
                    return Err("__builtin_va_arg requires a va_list object".to_string());
                };
                (self.va_load(addr.clone(), CType::Pointer), addr)
            }
        };
        let alignment = if slot == 4 {
            4
        } else if indirect {
            8
        } else {
            ft.alignment_with(&self.struct_defs).min(16)
        };
        let ptr = self.emit_aligned_pointer(cursor, alignment);
        let value = if indirect {
            self.va_load(ptr.clone(), CType::Pointer)
        } else {
            ptr.clone()
        };
        let dst = self.fresh_tmp_full(&ft);
        if ft.is_struct() || ft.is_vector() {
            if let TackyVal::Var(ref name) = dst {
                self.emit_struct_copy_to(value, name, size);
            }
        } else {
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: value,
                dst: dst.clone(),
            });
        }
        let bytes = if indirect {
            8
        } else {
            // An empty structure occupies no argument slot.
            size.div_ceil(slot)
                .checked_mul(slot)
                .ok_or("__builtin_va_arg slot overflow")?
        };
        let next = self.va_binary(
            TackyBinaryOp::Add,
            ptr,
            i64::try_from(bytes).map_err(|_| "__builtin_va_arg slot is too large")?,
            CType::Pointer,
        );
        if matches!(ap, Exp::Var(_)) {
            self.emit(TackyInstr::Copy {
                src: next,
                dst: dest,
            });
        } else {
            self.emit(TackyInstr::Store {
                volatile: false,
                src: next,
                dst_ptr: dest,
            });
        }
        Ok((dst, ft.to_ctype()))
    }

    fn sysv_va_arg(&mut self, ap: Exp, ft: FullType) -> TackyResult<(TackyVal, CType)> {
        use ParamClass::{Integer, Memory, Sse};
        use TackyBinaryOp as Op;
        let ap = self.va_address(ap)?;
        let ty = ft.to_ctype();
        let size = ft.byte_size_with(&self.struct_defs);
        let classes = match &ft {
            FullType::Struct(tag) => self.classify_struct_abi(
                self.struct_defs
                    .get(tag)
                    .ok_or_else(|| format!("incomplete va_arg type {tag}"))?,
            ),
            FullType::Vector { complex: false, .. } if matches!(size, 8 | 16) => vec![Sse],
            FullType::Vector { .. } if size > 16 => vec![Memory],
            _ if ty == CType::LongDouble => vec![Memory],
            _ if ty.is_floating() => vec![Sse; size.div_ceil(8)],
            _ => vec![Integer; size.div_ceil(8)],
        };
        let dst = self.fresh_tmp_full(&ft);
        let stack = self.fresh_label("va_stack");
        let done = self.fresh_label("va_done");
        if !classes.contains(&Memory) && size != 0 {
            // Both banks must fit before advancing either cursor. A spilled
            // aggregate leaves remaining registers available for later args.
            let mut slots = Vec::new();
            for (class, field, stride, limit) in [(Integer, 0, 8, 48), (Sse, 4, 16, 176)] {
                let count = classes.iter().filter(|c| **c == class).count();
                if count == 0 {
                    continue;
                }
                let addr = self.va_binary(Op::Add, ap.clone(), field, CType::Pointer);
                let offset = self.va_load(addr.clone(), CType::Int);
                let next =
                    self.va_binary(Op::Add, offset.clone(), stride * count as i64, CType::Int);
                let spill = self.va_binary(Op::GreaterThan, next.clone(), limit, CType::Int);
                self.emit(TackyInstr::JumpIfNotZero(spill, stack.clone()));
                slots.push((class, addr, offset, next, stride));
            }
            let area = self.va_binary(Op::Add, ap.clone(), 16, CType::Pointer);
            let base = self.va_load(area, CType::Pointer);
            for (class, addr, offset, next, stride) in slots {
                self.emit(TackyInstr::Store {
                    volatile: false,
                    src: next,
                    dst_ptr: addr,
                });
                let index = self.convert_to(offset, CType::Int, CType::Long);
                let slot = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::AddPtr {
                    ptr: base.clone(),
                    index,
                    scale: 1,
                    dst: slot.clone(),
                });
                if ty == CType::Struct || ft.is_complex() {
                    let result = self.fresh_tmp(CType::Pointer);
                    self.emit(TackyInstr::GetAddress {
                        src: dst.clone(),
                        dst: result.clone(),
                    });
                    for (j, (i, _)) in classes
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| **c == class)
                        .enumerate()
                    {
                        let from = self.va_binary(
                            Op::Add,
                            slot.clone(),
                            stride * j as i64,
                            CType::Pointer,
                        );
                        let to =
                            self.va_binary(Op::Add, result.clone(), 8 * i as i64, CType::Pointer);
                        self.emit_struct_copy_ptr_to_ptr(from, to, (size - 8 * i).min(8));
                    }
                } else {
                    self.emit(TackyInstr::Load {
                        volatile: false,
                        src_ptr: slot,
                        dst: dst.clone(),
                    });
                }
            }
            self.emit(TackyInstr::Jump(done.clone()));
            self.emit(TackyInstr::Label(stack));
        }
        let overflow = self.va_binary(Op::Add, ap, 8, CType::Pointer);
        let cursor = self.va_load(overflow.clone(), CType::Pointer);
        let ptr =
            self.emit_aligned_pointer(cursor, ft.alignment_with(&self.struct_defs).clamp(8, 16));
        let next = self.va_binary(
            Op::Add,
            ptr.clone(),
            8 * size.div_ceil(8) as i64,
            CType::Pointer,
        );
        self.emit(TackyInstr::Store {
            volatile: false,
            src: next,
            dst_ptr: overflow,
        });
        if ty == CType::Struct || ft.is_vector() {
            if let TackyVal::Var(ref name) = dst {
                self.emit_struct_copy_to(ptr, name, size);
            }
        } else {
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: dst.clone(),
            });
        }
        self.emit(TackyInstr::Label(done));
        Ok((dst, ty))
    }

    fn aapcs_va_arg(&mut self, ap: Exp, ft: FullType) -> TackyResult<(TackyVal, CType)> {
        use TackyBinaryOp as Op;
        let ap = self.va_address(ap)?;
        let ty = ft.to_ctype();
        let size = ft.byte_size_with(&self.struct_defs);
        let hfa = match &ft {
            FullType::Struct(tag) => self
                .struct_defs
                .get(tag)
                .and_then(|d| d.hfa_layout_with(&self.struct_defs)),
            // A complex argument is passed like a pair of its real components,
            // each in its own SIMD register. Short vectors use one register.
            _ if ft.is_complex() && ty.is_floating() => Some(HfaLayout { elem: ty, count: 2 }),
            _ => None,
        };
        let fp = ty.is_floating()
            || hfa.is_some()
            || (ft.is_vector() && !ft.is_complex() && matches!(size, 8 | 16));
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
            volatile: false,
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
            volatile: false,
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
        if ty == CType::Struct || ft.is_vector() {
            if let TackyVal::Var(ref name) = dst {
                self.emit_struct_copy_to(value, name, size);
            }
        } else {
            self.emit(TackyInstr::Load {
                volatile: false,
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
