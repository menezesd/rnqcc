//! Stores the values matched by [`crate::initializer`] into objects.

use super::*;
use crate::initializer::{is_string, offset_overflow, Context};

/// Characters stored at once when a string initializes an array.
const STRING_CHUNK: usize = 8;

impl Context for TackyGen {
    fn structs(&self) -> &IndexMap<String, StructDef> {
        &self.struct_defs
    }

    fn type_of(&self, value: &Exp) -> Option<FullType> {
        Some(self.typeof_exp(value))
    }

    fn constant(&self, value: &Exp) -> Option<i64> {
        Self::eval_designator_index(value)
    }
}

impl TackyGen {
    /// Stores the values of `init` into the cleared object `name` of type `ft`.
    pub(super) fn emit_aggregate_initializer(
        &mut self,
        name: &str,
        ft: &FullType,
        init: &Exp,
    ) -> TackyResult<()> {
        let leaves = crate::initializer::match_initializer(self, ft, init, false)?;
        let mut shared: HashMap<usize, Exp> = HashMap::new();
        for leaf in leaves.all {
            let mut value = leaf.value.into_owned();
            if let Some(id) = leaf.shared {
                value = match shared.get(&id) {
                    Some(value) => value.clone(),
                    None => {
                        let value = self.emit_shared_value(value)?;
                        shared.insert(id, value.clone());
                        value
                    }
                };
            }
            let offset = i64::try_from(leaf.offset)
                .map_err(|_| "initializer offset is too large".to_string())?;
            match &leaf.bit_field {
                Some(member) => {
                    self.emit_struct_member_initializer(name, member, &value, offset)?
                }
                None if leaf.ft.is_array() && is_string(&value) => {
                    self.emit_string_initializer(name, &leaf.ft, &value, offset, leaf.size)?;
                }
                None => self.emit_initializer_value_at(name, &leaf.ft, &value, offset)?,
            }
        }
        Ok(())
    }

    pub(super) fn build_static_initializer(
        &mut self,
        ft: &FullType,
        init: &Exp,
    ) -> TackyResult<Vec<StaticInit>> {
        let mut builder = StaticInitBuilder::new();
        let leaves = crate::initializer::match_initializer(self, ft, init, true)?;
        for leaf in leaves.all {
            match (
                &leaf.bit_field,
                leaf.bit_field.as_ref().and_then(|m| m.bit_width),
            ) {
                (Some(member), Some(width)) => {
                    let ty = member.member_type;
                    let raw =
                        self.eval_static_scalar_init_for_type(&Some(leaf.value.into_owned()), ty)?;
                    let value = convert_init_value(raw, ty);
                    builder.put_bit_field(leaf.offset, member, value, width)?;
                }
                _ => {
                    self.put_static_initializer(&mut builder, &leaf.ft, &leaf.value, leaf.offset)?
                }
            }
        }
        let size = ft.byte_size_with(&self.struct_defs);
        let total_bytes = size.max(builder.last_end).max(leaves.list_end);
        builder.finish(total_bytes)
    }

    /// Evaluates the value of a range designator once.
    fn emit_shared_value(&mut self, value: Exp) -> TackyResult<Exp> {
        let ft = self.typeof_exp(&value);
        if !(ft.is_scalar() || ft.is_pointer()) || ft.is_vector() {
            return Ok(value);
        }
        let (val, ty) = self.emit_exp(value)?;
        let name = self.fresh_var_name();
        self.register_var(&name, ft.clone());
        let src = self.convert_to(val, ty, ft.to_ctype());
        self.emit(TackyInstr::Copy {
            src,
            dst: TackyVal::Var(name.clone()),
        });
        Ok(Exp::Var(name))
    }

    fn emit_string_initializer(
        &mut self,
        name: &str,
        ft: &FullType,
        value: &Exp,
        offset: i64,
        size: usize,
    ) -> TackyResult<()> {
        let Exp::StringLiteral(text) = value else {
            let elem = Self::array_scalar_type(ft);
            return self.emit_prefixed_string_to_local_array(name, value, elem, offset, size);
        };
        let mut bytes = c_string_bytes(text);
        bytes.truncate(size);
        let mut at = offset;
        for chunk in bytes.chunks(STRING_CHUNK) {
            let mut rest = chunk;
            while !rest.is_empty() {
                let (width, ty) = match rest.len() {
                    8 if pointer_size() == 8 => (8, CType::Long),
                    4.. => (4, CType::Int),
                    2.. => (2, CType::Short),
                    _ => (1, CType::Char),
                };
                let mut word = [0u8; 8];
                word[..width].copy_from_slice(&rest[..width]);
                let bits = 64 - 8 * width as u32;
                let constant = (i64::from_le_bytes(word) << bits) >> bits;
                // The object is already clear.
                if constant != 0 {
                    let src = self.fresh_tmp(ty);
                    self.emit(TackyInstr::Copy {
                        src: TackyVal::Constant(constant),
                        dst: src.clone(),
                    });
                    self.emit(TackyInstr::CopyToOffset {
                        src,
                        dst_name: name.to_string(),
                        offset: at,
                    });
                }
                at = offset_overflow(at.checked_add(width as i64))?;
                rest = &rest[width..];
            }
        }
        Ok(())
    }
}
