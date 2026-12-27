//! Conservative byte ranges for nonvolatile scalar memory operations.
//!
//! A pointer parameter with no assignments has a stable value. Its target is
//! unknown, but two constant offsets from *that same value* can be compared.
//! Distinct parameters can alias. Only an address of a named object establishes
//! storage identity, and even distinct static names may be linker aliases.

use super::instr_utils::for_each_instr_defined_var;
use crate::cfg::Cfg;
use crate::types::{CType, TackyInstr as I, TackyVal as V};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Eq, PartialEq)]
enum Base {
    Object(String),
    Pointer(String),
}

#[derive(Clone)]
struct Origin {
    base: Base,
    offset: i64,
}

pub(super) struct Access {
    origin: Origin,
    end: i64,
}

impl Origin {
    fn range(self, ty: CType) -> Option<Access> {
        let width = ty.size();
        // Exclude untyped aggregates and address wraparound, including on
        // ILP32. A byte just beyond the last byte is the exclusive end.
        let end = self.offset.checked_add(i64::from(width))?;
        if width == 0 || self.offset < i64::from(i32::MIN) || end > i64::from(i32::MAX) {
            return None;
        }
        Some(Access { origin: self, end })
    }
}

impl Access {
    pub(super) fn object(name: &str, offset: i64, ty: CType) -> Option<Self> {
        Origin {
            base: Base::Object(name.to_owned()),
            offset,
        }
        .range(ty)
    }

    pub(super) fn may_overlap(&self, other: &Self, statics: &HashSet<String>) -> bool {
        if self.origin.base == other.origin.base {
            return self.origin.offset < other.end && other.origin.offset < self.end;
        }
        match (&self.origin.base, &other.origin.base) {
            (Base::Object(a), Base::Object(b)) => statics.contains(a) && statics.contains(b),
            _ => true,
        }
    }
}

pub(super) struct PointsTo<'a> {
    types: &'a IndexMap<String, CType>,
    escaped: &'a HashSet<String>,
    statics: &'a HashSet<String>,
    assigned: HashSet<String>,
    origins: HashMap<String, Origin>,
}

impl<'a> PointsTo<'a> {
    pub(super) fn new(
        cfg: &Cfg,
        types: &'a IndexMap<String, CType>,
        escaped: &'a HashSet<String>,
        statics: &'a HashSet<String>,
    ) -> Self {
        let mut result = Self {
            types,
            escaped,
            statics,
            assigned: HashSet::new(),
            origins: HashMap::new(),
        };
        let mut multiple = HashSet::new();
        let mut definitions = Vec::new();
        for i in cfg.blocks.iter().flat_map(|b| &b.instructions) {
            for_each_instr_defined_var(i, |name| {
                if types.get(name) == Some(&CType::Pointer)
                    && !result.assigned.insert(name.to_owned())
                {
                    multiple.insert(name.to_owned());
                }
            });
            if let I::GetAddress { dst: V::Var(n), .. }
            | I::Copy { dst: V::Var(n), .. }
            | I::AddPtr { dst: V::Var(n), .. } = i
            {
                // A parameter has an implicit incoming definition in addition
                // to any explicit assignment on a conditional path.
                if n.starts_with("__rnqcc_tmp.")
                    && types.get(n) == Some(&CType::Pointer)
                    && !escaped.contains(n)
                    && !statics.contains(n)
                {
                    definitions.push((n, i));
                }
            }
        }
        // Forward references are unusual. A bounded iteration loses precision
        // on very long chains without having to chase cycles in the CFG.
        for _ in 0..8 {
            let before = result.origins.len();
            definitions.retain(|&(name, i)| {
                if multiple.contains(name) {
                    return false;
                }
                if let Some(origin) = result.definition(i) {
                    result.origins.insert(name.clone(), origin);
                    false
                } else {
                    true
                }
            });
            if definitions.is_empty() || before == result.origins.len() {
                break;
            }
        }
        result
    }

    fn pointer(&self, name: &str) -> Option<Origin> {
        if let Some(origin) = self.origins.get(name) {
            return Some(origin.clone());
        }
        if self.types.get(name) != Some(&CType::Pointer)
            || self.assigned.contains(name)
            || self.escaped.contains(name)
            || self.statics.contains(name)
        {
            return None;
        }
        Some(Origin {
            base: Base::Pointer(name.to_owned()),
            offset: 0,
        })
    }

    fn definition(&self, instr: &I) -> Option<Origin> {
        match instr {
            I::GetAddress {
                src: V::Var(name), ..
            } => Some(Origin {
                base: Base::Object(name.clone()),
                offset: 0,
            }),
            I::Copy { src: V::Var(p), .. } => self.pointer(p),
            I::AddPtr {
                ptr: V::Var(p),
                index: V::Constant(k),
                scale,
                ..
            } => {
                let mut origin = self.pointer(p)?;
                origin.offset = origin.offset.checked_add(k.checked_mul(*scale)?)?;
                Some(origin)
            }
            _ => None,
        }
    }

    pub(super) fn indirect(&self, pointer: &str, ty: CType) -> Option<Access> {
        self.pointer(pointer)?.range(ty)
    }

    pub(super) fn write(&self, instr: &I) -> Option<Access> {
        let ty = |src: &V| match src {
            V::Var(name) => self.types.get(name).copied(),
            V::Constant(k) if i32::try_from(*k).is_ok() => Some(CType::Int),
            V::Constant(_) => Some(CType::Long),
            V::DoubleConstant(_) => Some(CType::Double),
            V::Int128Constant(_) | V::UInt128Constant(_) => Some(CType::Int128),
        };
        match instr {
            I::Store {
                src,
                dst_ptr: V::Var(p),
                volatile: false,
            } => self.indirect(p, ty(src)?),
            I::CopyToOffset {
                src,
                dst_name,
                offset,
            } => Access::object(dst_name, *offset, ty(src)?),
            _ => None,
        }
    }
}
