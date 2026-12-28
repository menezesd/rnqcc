//! Forward known bytes of local aggregates within one straight-line region.
//! Every target currently uses little-endian object representations.
use super::{Addresses, CType, HashMap, HashSet, IndexMap, Op, TackyFunction, I, V};
use crate::optimize::constant_folding::{
    cast_integer_constant, evaluate_integer, is_integer_scalar_type,
};
use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};

type Types = IndexMap<String, CType>;
type Sizes = IndexMap<String, usize>;

#[derive(Default)]
struct Memory {
    pointers: Addresses,
    values: HashMap<String, i64>,
    bytes: HashMap<String, HashMap<usize, u8>>,
}

impl Memory {
    fn scalar(&self, src: &V, types: &Types) -> Option<(i64, usize)> {
        match src {
            V::Constant(k) if i32::try_from(*k).is_ok() => Some((*k, 4)),
            V::Var(n) => {
                let ty = *types.get(n)?;
                if is_integer_scalar_type(ty) && ty.size() <= 8 {
                    Some((*self.values.get(n)?, ty.size() as usize))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn write(
        &mut self,
        base: &str,
        offset: i64,
        src: &V,
        types: &Types,
        sizes: &Sizes,
        statics: &HashSet<String>,
    ) {
        let known = self.scalar(src, types).and_then(|(value, width)| {
            let start = usize::try_from(offset).ok()?;
            let end = start.checked_add(width)?;
            (end <= *sizes.get(base)? && !statics.contains(base)).then_some((start..end, value))
        });
        if let Some((range, value)) = known {
            let bytes = self.bytes.entry(base.to_owned()).or_default();
            bytes.extend(range.zip(value.to_le_bytes()));
        } else {
            self.bytes.remove(base);
        }
    }

    fn read(&self, base: &str, offset: i64, ty: CType) -> Option<i64> {
        if !is_integer_scalar_type(ty) || ty.size() > 8 {
            return None;
        }
        let start = usize::try_from(offset).ok()?;
        let bytes = self.bytes.get(base)?;
        let mut data = [0; 8];
        for (j, byte) in data[..ty.size() as usize].iter_mut().enumerate() {
            *byte = *bytes.get(&start.checked_add(j)?)?;
        }
        Some(cast_integer_constant(i64::from_le_bytes(data), ty))
    }

    fn replacement(&self, i: &I, types: &Types, sizes: &Sizes) -> Option<I> {
        let (name, value) = match i {
            I::CopyFromOffset {
                src_name,
                offset,
                dst: V::Var(name),
            } => (name, self.read(src_name, *offset, *types.get(name)?)?),
            I::Load {
                volatile: false,
                src_ptr,
                dst: V::Var(name),
            } => {
                let a = self.pointers.get(src_ptr)?;
                (name, self.read(&a.name, a.offset, *types.get(name)?)?)
            }
            I::Binary {
                op,
                left: V::Var(l),
                right: V::Var(r),
                dst: V::Var(name),
            } if types.get(l)? == &CType::Pointer && types.get(r)? == &CType::Pointer => {
                let a = self.pointers.0.get(l)?;
                let b = self.pointers.0.get(r)?;
                let size = i64::try_from(*sizes.get(&a.name)?).ok()?;
                if a.name != b.name
                    || !(0..=size).contains(&a.offset)
                    || !(0..=size).contains(&b.offset)
                {
                    return None;
                }
                let result = match op {
                    Op::Equal => a.offset == b.offset,
                    Op::NotEqual => a.offset != b.offset,
                    Op::LessThan => a.offset < b.offset,
                    Op::LessEqual => a.offset <= b.offset,
                    Op::GreaterThan => a.offset > b.offset,
                    Op::GreaterEqual => a.offset >= b.offset,
                    _ => return None,
                };
                (name, i64::from(result))
            }
            _ => return None,
        };
        Some(I::Copy {
            src: V::Constant(value),
            dst: V::Var(name.clone()),
        })
    }

    fn update(&mut self, i: &I, types: &Types, sizes: &Sizes, statics: &HashSet<String>) {
        match i {
            I::CopyToOffset {
                src,
                dst_name,
                offset,
            } => {
                self.write(dst_name, *offset, src, types, sizes, statics);
                self.values.remove(dst_name);
            }
            I::Store {
                volatile: false,
                src,
                dst_ptr,
            } => {
                if let Some(a) = self.pointers.get(dst_ptr).cloned() {
                    self.write(&a.name, a.offset, src, types, sizes, statics);
                } else {
                    self.bytes.clear();
                }
                self.values.clear();
            }
            I::Label(_)
            | I::InlineAsm(_)
            | I::FunCall { .. }
            | I::BuiltinSetjmp { .. }
            | I::AtomicFence
            | I::AtomicFetch { .. }
            | I::AtomicExchange { .. }
            | I::AtomicCompareExchange { .. }
            | I::AtomicCompareSwap { .. }
            | I::Store { .. }
            | I::Load { volatile: true, .. } => {
                self.pointers.0.clear();
                self.values.clear();
                self.bytes.clear();
                return;
            }
            _ => {
                let value = evaluate_integer(i, types, |n| self.values.get(n).copied());
                for_each_instr_defined_var(i, |n| {
                    self.values.remove(n);
                    self.bytes.remove(n);
                });
                if let Some((n, value)) = value {
                    if !statics.contains(n) && !sizes.contains_key(n) {
                        self.values.insert(n.to_owned(), value);
                    }
                }
            }
        }
        self.pointers.track(i, types);
    }
}

/// Name the local object in loads and stores through its address, so that
/// taking the address for `s.x += 1` does not keep `s` in memory.
pub(in crate::optimize) fn access_directly(
    f: &mut TackyFunction,
    types: &Types,
    sizes: &Sizes,
    statics: &HashSet<String>,
) -> bool {
    let mut definitions: HashMap<String, usize> = HashMap::new();
    for i in &f.body {
        for_each_instr_defined_var(i, |n| {
            if let Some(count) = definitions.get_mut(n) {
                *count += 1;
            } else {
                definitions.insert(n.to_owned(), 1);
            }
        });
    }
    // A temporary with one definition holds the same address wherever it
    // is used, whatever was called or stored in between.
    let mut pointers = Addresses::default();
    let mut changed = false;
    for i in &mut f.body {
        let object = |pointer: &V, value: &V| {
            let a = pointers.get(pointer)?;
            let width = match value {
                V::Constant(k) if i32::try_from(*k).is_ok() => 4,
                V::Var(n) => match types.get(n)? {
                    CType::Float | CType::Double | CType::Vector128 | CType::Vector256 => {
                        types.get(n)?.size()
                    }
                    ty if is_integer_scalar_type(*ty) && ty.size() <= 8 => ty.size(),
                    CType::Pointer => 8,
                    _ => return None,
                },
                _ => return None,
            };
            let size = i64::try_from(*sizes.get(&a.name)?).ok()?;
            (a.offset >= 0
                && a.offset.checked_add(i64::from(width))? <= size
                && !statics.contains(&a.name))
            .then(|| a.clone())
        };
        let direct = match i {
            I::Load {
                volatile: false,
                src_ptr,
                dst,
            } => object(src_ptr, dst).map(|a| I::CopyFromOffset {
                src_name: a.name,
                offset: a.offset,
                dst: dst.clone(),
            }),
            I::Store {
                volatile: false,
                src,
                dst_ptr,
            } => object(dst_ptr, src).map(|a| I::CopyToOffset {
                src: src.clone(),
                dst_name: a.name,
                offset: a.offset,
            }),
            _ => None,
        };
        if let Some(direct) = direct {
            *i = direct;
            changed = true;
            continue;
        }
        if matches!(
            i,
            I::GetAddress { .. } | I::Copy { .. } | I::Binary { .. } | I::AddPtr { .. }
        ) {
            pointers.track(i, types);
            for_each_instr_defined_var(i, |n| {
                if definitions.get(n) != Some(&1) {
                    pointers.0.remove(n);
                }
            });
        }
    }
    if changed {
        remove_unused_addresses(f, &pointers);
    }
    changed
}

fn remove_unused_addresses(f: &mut TackyFunction, pointers: &Addresses) {
    let mut uses: HashMap<String, usize> = HashMap::new();
    for i in &f.body {
        for_each_instr_source_var(i, |n| {
            if pointers.0.contains_key(n) {
                *uses.entry(n.to_owned()).or_default() += 1;
            }
        });
    }
    let mut keep = vec![true; f.body.len()];
    for (i, keep) in f.body.iter().zip(&mut keep).rev() {
        let (I::GetAddress { dst: V::Var(n), .. }
        | I::Copy { dst: V::Var(n), .. }
        | I::Binary { dst: V::Var(n), .. }
        | I::AddPtr { dst: V::Var(n), .. }) = i
        else {
            continue;
        };
        if pointers.0.contains_key(n) && uses.get(n).is_none_or(|count| *count == 0) {
            *keep = false;
            for_each_instr_source_var(i, |n| {
                if let Some(count) = uses.get_mut(n) {
                    *count -= 1;
                }
            });
        }
    }
    let mut keep = keep.into_iter();
    f.body.retain(|_| keep.next().unwrap_or(true));
}

pub(in crate::optimize) fn forward(
    f: &mut TackyFunction,
    types: &Types,
    sizes: &Sizes,
    statics: &HashSet<String>,
) -> bool {
    if !f
        .body
        .iter()
        .any(|i| matches!(i, I::GetAddress { .. } | I::CopyToOffset { .. }))
    {
        return false;
    }
    let mut changed = access_directly(f, types, sizes, statics);
    let mut memory = Memory::default();
    for i in &mut f.body {
        if let Some(new) = memory.replacement(i, types, sizes) {
            *i = new;
            changed = true;
        }
        memory.update(i, types, sizes, statics);
    }
    changed
}
