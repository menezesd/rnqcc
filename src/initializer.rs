//! Braced initializers.
//!
//! An initializer list is first matched against the type of the object, which
//! gives the value of each scalar, string or whole structure in it. This is
//! where designators, elided braces and later values that replace earlier ones
//! are dealt with, for static and automatic objects alike. Members that are not
//! mentioned are zero: automatic objects have been cleared by the caller.

use crate::types::*;
use indexmap::IndexMap;
use std::borrow::Cow;
use std::collections::HashMap;

type Outcome<T> = Result<T, String>;

/// What matching needs to know about the translation unit.
pub(crate) trait Context {
    fn structs(&self) -> &IndexMap<String, StructDef>;
    fn type_of(&self, value: &Exp) -> Option<FullType>;
    fn constant(&self, value: &Exp) -> Option<i64>;
}

/// One value to store into the object.
pub(crate) struct Leaf<'a> {
    pub(crate) ft: FullType,
    pub(crate) offset: usize,
    pub(crate) size: usize,
    pub(crate) bit_field: Option<StructMember>,
    pub(crate) value: Cow<'a, Exp>,
    /// Set when a range designator stores the same value more than once.
    pub(crate) shared: Option<usize>,
}

/// The rest of a brace-enclosed list. A designator's value takes the place of
/// the next item, because elided braces may continue after it.
#[derive(Clone, Copy)]
struct Items<'a> {
    rest: &'a [Exp],
    designated: Option<&'a Exp>,
}

impl<'a> Items<'a> {
    fn peek(&self) -> Option<&'a Exp> {
        self.designated.or(self.rest.first())
    }

    fn advance(&mut self) {
        if self.designated.take().is_none() {
            self.rest = self.rest.get(1..).unwrap_or_default();
        }
    }
}

/// A subobject, and the position after it in the enclosing aggregate.
struct Part {
    ft: FullType,
    offset: usize,
    bit_field: Option<StructMember>,
    /// A trailing array without a size, which grows with its initializer.
    flexible: bool,
    next: usize,
}

#[derive(Default)]
pub(crate) struct Leaves<'a> {
    pub(crate) all: Vec<Leaf<'a>>,
    /// End of the last byte that has a value.
    end: usize,
    /// End of the last aggregate with a list of its own, even an empty one.
    pub(crate) list_end: usize,
    shared: usize,
    /// The member last initialized in each union, by offset and tag.
    unions: HashMap<(usize, String), usize>,
    is_static: bool,
}

impl<'a> Leaves<'a> {
    /// Forgets values that a later one for the whole of `offset..end` replaces.
    fn replace(&mut self, offset: usize, end: usize) {
        if offset < self.end {
            self.all
                .retain(|leaf| leaf.offset < offset || leaf.offset + leaf.size > end);
        }
    }

    fn push(&mut self, leaf: Leaf<'a>) {
        let bytes = match &leaf.bit_field {
            Some(member) if !member.reverse_storage_order => {
                let bits =
                    usize::from(member.bit_offset) + usize::from(member.bit_width.unwrap_or(0));
                bits.div_ceil(8)
            }
            _ => leaf.size,
        };
        let end = leaf.offset + bytes;
        if leaf.bit_field.is_none() {
            self.replace(leaf.offset, end);
        }
        self.end = self.end.max(end);
        self.all.push(leaf);
    }
}

pub(crate) fn is_string(value: &Exp) -> bool {
    matches!(
        value,
        Exp::StringLiteral(_)
            | Exp::WideStringLiteral(_)
            | Exp::Utf16StringLiteral(_)
            | Exp::Utf32StringLiteral(_)
    )
}

fn is_array_literal(value: &Exp) -> bool {
    matches!(value, Exp::Cast(_, Some(ft), list)
        if ft.is_array() && matches!(**list, Exp::ArrayInit(_)))
}

fn vector_literal(ft: &FullType, list: Exp) -> Exp {
    Exp::Cast(ft.to_ctype(), Some(ft.clone()), Box::new(list))
}

pub(crate) fn offset_overflow<T>(value: Option<T>) -> Result<T, String> {
    value.ok_or_else(|| "initializer offset is too large".to_string())
}

/// Matches `init` with an object of type `ft`.
pub(crate) fn match_initializer<'a, C: Context>(
    context: &C,
    ft: &FullType,
    init: &'a Exp,
    is_static: bool,
) -> Outcome<Leaves<'a>> {
    let mut leaves = Leaves {
        is_static,
        ..Leaves::default()
    };
    let whole = Part {
        ft: ft.clone(),
        offset: 0,
        bit_field: None,
        flexible: false,
        next: 0,
    };
    match_value(context, &whole, init, &mut leaves)?;
    Ok(leaves)
}

/// The number of elements a braced list gives to an array of `elem`.
pub(crate) fn element_count<C: Context>(
    context: &C,
    elem: &FullType,
    init: &Exp,
) -> Outcome<Option<usize>> {
    let array = FullType::Array {
        elem: Box::new(elem.clone()),
        size: 0,
    };
    let stride = offset_overflow(elem.checked_byte_size_with(context.structs()))?;
    let leaves = match_initializer(context, &array, init, true)?;
    let end = leaves.end.max(leaves.list_end);
    Ok((stride != 0).then(|| end.div_ceil(stride)))
}

/// Matches a complete initializer for `part`: a braced list or a value of
/// the right type.
fn match_value<'a, C: Context>(
    context: &C,
    part: &Part,
    value: &'a Exp,
    leaves: &mut Leaves<'a>,
) -> Outcome<()> {
    let size = offset_overflow(part.ft.checked_byte_size_with(context.structs()))?;
    let end = offset_overflow(part.offset.checked_add(size))?;
    let leaf = |value: Cow<'a, Exp>| Leaf {
        ft: part.ft.clone(),
        offset: part.offset,
        size,
        bit_field: part.bit_field.clone(),
        value,
        shared: None,
    };
    let value = match value {
        // `int a[3] = (int[3]){1, 2, 3}` copies the literal's own list.
        Exp::Cast(_, _, list) if part.ft.is_array() && is_array_literal(value) => list,
        // A static object needs the contents of a structure literal.
        Exp::Cast(_, _, list)
            if leaves.is_static && part.ft.is_struct() && matches!(**list, Exp::ArrayInit(_)) =>
        {
            list
        }
        value => value,
    };
    let Exp::ArrayInit(elems) = value else {
        leaves.push(leaf(Cow::Borrowed(value)));
        return Ok(());
    };
    match &part.ft {
        FullType::Array { elem, .. } => {
            let flexible = |tag| {
                let def: Option<&StructDef> = context.structs().get(tag);
                def.is_some_and(|def| def.members.iter().any(|member| member.flexible_array))
            };
            if matches!(elem.as_ref(), FullType::Struct(tag) if flexible(tag)) {
                return Err("initialization of flexible array member".to_string());
            }
            if let [string] = elems.as_slice() {
                if is_string(string) && elem.is_scalar() {
                    return match_value(context, part, string, leaves);
                }
            }
            leaves.replace(part.offset, end);
            leaves.list_end = leaves.list_end.max(end);
            match_list(context, &part.ft, part.offset, elems, leaves)
        }
        FullType::Struct(_) => {
            leaves.replace(part.offset, end);
            leaves.list_end = leaves.list_end.max(end);
            match_list(context, &part.ft, part.offset, elems, leaves)
        }
        FullType::Vector { complex: false, .. } => {
            leaves.push(leaf(Cow::Owned(vector_literal(&part.ft, value.clone()))));
            Ok(())
        }
        FullType::Vector { .. } => {
            leaves.push(leaf(Cow::Borrowed(value)));
            Ok(())
        }
        _ => match elems.first() {
            Some(Exp::DesignatedInit(..)) => Err(format!(
                "invalid initializer designator for type {:?}",
                part.ft
            )),
            // A scalar may have braces of its own.
            Some(first) => match_value(context, part, first, leaves),
            None => {
                leaves.replace(part.offset, end);
                Ok(())
            }
        },
    }
}

fn match_list<'a, C: Context>(
    context: &C,
    ft: &FullType,
    offset: usize,
    elems: &'a [Exp],
    leaves: &mut Leaves<'a>,
) -> Outcome<()> {
    let mut items = Items {
        rest: elems,
        designated: None,
    };
    let mut position = 0;
    while let Some(item) = items.rest.first() {
        if let Exp::DesignatedInit(path, value) = item {
            items.rest = &items.rest[1..];
            position = match_path(context, ft, offset, path, value, &mut items, leaves)?;
        } else if let Some(part) = part_at(context, ft, offset, position)? {
            select_member(context, ft, offset, position, leaves);
            position = part.next;
            match_part(context, &part, &mut items, leaves)?;
        } else {
            // More values than there are members.
            items.advance();
        }
    }
    Ok(())
}

/// Matches the members of `ft` from `position` on with the next items, up
/// to the next designator, which belongs to the enclosing braces.
fn match_elided<'a, C: Context>(
    context: &C,
    ft: &FullType,
    offset: usize,
    mut position: usize,
    items: &mut Items<'a>,
    leaves: &mut Leaves<'a>,
) -> Outcome<()> {
    while let Some(item) = items.peek() {
        if matches!(item, Exp::DesignatedInit(..)) {
            break;
        }
        let Some(part) = part_at(context, ft, offset, position)? else {
            break;
        };
        select_member(context, ft, offset, position, leaves);
        position = part.next;
        match_part(context, &part, items, leaves)?;
    }
    Ok(())
}

/// Matches one subobject with the next item, or with several if its braces
/// were left out.
fn match_part<'a, C: Context>(
    context: &C,
    part: &Part,
    items: &mut Items<'a>,
    leaves: &mut Leaves<'a>,
) -> Outcome<()> {
    let Some(item) = items.peek() else {
        return Ok(());
    };
    if part.flexible && !leaves.is_static {
        return Err("initialization of flexible array member".to_string());
    }
    let braced = matches!(item, Exp::ArrayInit(_));
    let elided = !braced
        && match &part.ft {
            FullType::Array { elem, .. } => {
                !(is_string(item) && elem.is_scalar() || is_array_literal(item))
            }
            FullType::Struct(_) => {
                is_string(item) || context.type_of(item).as_ref() != Some(&part.ft)
            }
            _ => false,
        };
    if elided {
        let before = items.rest.len() + usize::from(items.designated.is_some());
        match_elided(context, &part.ft, part.offset, 0, items, leaves)?;
        if before == items.rest.len() + usize::from(items.designated.is_some()) {
            // An aggregate without members takes no value.
            items.advance();
        }
        return Ok(());
    }
    if let FullType::Vector {
        lanes,
        complex: false,
        ..
    } = part.ft
    {
        if !braced && !context.type_of(item).is_some_and(|ft| ft.is_vector()) {
            let mut list = Vec::new();
            while let Some(item) = items.peek().filter(|_| list.len() < lanes) {
                match item {
                    Exp::DesignatedInit(..) => break,
                    Exp::ArrayInit(inner) => {
                        list.push(inner.first().cloned().unwrap_or(Exp::Constant(0)))
                    }
                    _ => list.push(item.clone()),
                }
                items.advance();
            }
            let size = offset_overflow(part.ft.checked_byte_size_with(context.structs()))?;
            leaves.push(Leaf {
                ft: part.ft.clone(),
                offset: part.offset,
                size,
                bit_field: None,
                value: Cow::Owned(vector_literal(&part.ft, Exp::ArrayInit(list))),
                shared: None,
            });
            return Ok(());
        }
    }
    items.advance();
    match_value(context, part, item, leaves)
}

/// Matches a designator and the items that continue after it inside the
/// subobject it names. Returns the position after its first step.
fn match_path<'a, C: Context>(
    context: &C,
    ft: &FullType,
    offset: usize,
    path: &[Designator],
    value: &'a Exp,
    items: &mut Items<'a>,
    leaves: &mut Leaves<'a>,
) -> Outcome<usize> {
    let invalid = || format!("invalid initializer designator for type {ft:?}");
    let (step, rest) = path.split_first().ok_or_else(invalid)?;
    let follow = |part: &Part, items: &mut Items<'a>, leaves: &mut Leaves<'a>| {
        if rest.is_empty() {
            items.designated = Some(value);
            return match_part(context, part, items, leaves);
        }
        let position = match_path(context, &part.ft, part.offset, rest, value, items, leaves)?;
        match_elided(context, &part.ft, part.offset, position, items, leaves)
    };
    match (step, ft) {
        (Designator::Field(field), FullType::Struct(tag)) => {
            let def = context
                .structs()
                .get(tag)
                .ok_or_else(|| format!("Undefined struct: {tag}"))?;
            let index = def
                .members
                .iter()
                .position(|member| member.name == *field)
                .ok_or_else(|| format!("no member named '{field}' in {tag}"))?;
            // The member may belong to an anonymous structure, which is
            // then the current object for the items that follow.
            let group = def
                .anonymous
                .iter()
                .find(|group| (group.start..group.start + group.count).contains(&index));
            if let Some(group) = group {
                select_member(context, ft, offset, group.start, leaves);
                let part = part_at(context, ft, offset, group.start)?.ok_or_else(invalid)?;
                let next = match_path(context, &part.ft, part.offset, path, value, items, leaves)?;
                match_elided(context, &part.ft, part.offset, next, items, leaves)?;
                return Ok(position_after(context, tag, part.next));
            }
            select_member(context, ft, offset, index, leaves);
            let part = member_part(context, tag, offset, index)?;
            follow(&part, items, leaves)?;
            Ok(part.next)
        }
        (Designator::Index(index), FullType::Array { .. }) => {
            let index = designated_index(context, index, ft)?;
            let part = part_at(context, ft, offset, index)?.ok_or_else(invalid)?;
            follow(&part, items, leaves)?;
            Ok(part.next)
        }
        (Designator::IndexRange(first, last), FullType::Array { .. }) => {
            let (first, last) = (
                designated_index(context, first, ft)?,
                designated_index(context, last, ft)?,
            );
            if first > last {
                return Err("array designator range is empty".to_string());
            }
            let id = leaves.shared;
            leaves.shared += 1;
            let start = *items;
            for index in first..=last {
                *items = start;
                let count = leaves.all.len();
                let part = part_at(context, ft, offset, index)?.ok_or_else(invalid)?;
                follow(&part, items, leaves)?;
                // Values replaced by this one may have shortened the list.
                if first < last && rest.is_empty() && leaves.all.len() <= count + 1 {
                    if let Some(leaf) = leaves.all.last_mut() {
                        let constant = context.constant(&leaf.value).is_some();
                        if !constant && !matches!(*leaf.value, Exp::ArrayInit(_)) {
                            leaf.shared = Some(id);
                        }
                    }
                }
            }
            Ok(last + 1)
        }
        _ => Err(invalid()),
    }
}

fn designated_index<C: Context>(context: &C, index: &Exp, ft: &FullType) -> Outcome<usize> {
    let value = context
        .constant(index)
        .ok_or_else(|| "array designator must be constant".to_string())?;
    match (usize::try_from(value), ft) {
        (Ok(index), FullType::Array { size, .. }) if *size == 0 || index < *size => Ok(index),
        _ => Err(format!("array designator index {value} out of bounds")),
    }
}

/// A value for another member of a union replaces the earlier one.
fn select_member<'a, C: Context>(
    context: &C,
    ft: &FullType,
    offset: usize,
    index: usize,
    leaves: &mut Leaves<'a>,
) {
    let FullType::Struct(tag) = ft else {
        return;
    };
    let Some(def) = context.structs().get(tag).filter(|def| def.is_union) else {
        return;
    };
    let before = leaves.unions.insert((offset, tag.clone()), index);
    if before.is_some_and(|before| before != index) {
        leaves.replace(offset, offset.saturating_add(def.size));
    }
}

/// Only one member of a union takes a value from its list.
fn position_after<C: Context>(context: &C, tag: &str, next: usize) -> usize {
    match context.structs().get(tag) {
        Some(def) if def.is_union => def.members.len(),
        _ => next,
    }
}

fn member_part<C: Context>(context: &C, tag: &str, offset: usize, index: usize) -> Outcome<Part> {
    let member = context
        .structs()
        .get(tag)
        .and_then(|def| def.members.get(index))
        .ok_or_else(|| format!("Undefined struct: {tag}"))?;
    Ok(Part {
        ft: member.member_full_type.clone(),
        offset: offset_overflow(offset.checked_add(member.offset))?,
        bit_field: member.bit_width.map(|_| member.clone()),
        flexible: member.flexible_array,
        next: position_after(context, tag, index + 1),
    })
}

/// The element or member at `position` in an object of type `ft`. The
/// members of an anonymous structure are found through that structure.
fn part_at<C: Context>(
    context: &C,
    ft: &FullType,
    offset: usize,
    position: usize,
) -> Outcome<Option<Part>> {
    match ft {
        FullType::Array { elem, size } => {
            if *size != 0 && position >= *size {
                return Ok(None);
            }
            let stride = offset_overflow(elem.checked_byte_size_with(context.structs()))?;
            let at = position
                .checked_mul(stride)
                .and_then(|delta| offset.checked_add(delta));
            Ok(Some(Part {
                ft: elem.as_ref().clone(),
                offset: offset_overflow(at)?,
                bit_field: None,
                flexible: false,
                next: position + 1,
            }))
        }
        FullType::Struct(tag) => {
            let def = context
                .structs()
                .get(tag)
                .ok_or_else(|| format!("Undefined struct: {tag}"))?;
            if position >= def.members.len() {
                return Ok(None);
            }
            let group = def
                .anonymous
                .iter()
                .find(|group| group.start == position && group.count > 0);
            if let Some(group) = group {
                return Ok(Some(Part {
                    ft: FullType::Struct(group.tag.clone()),
                    offset: offset_overflow(offset.checked_add(group.offset))?,
                    bit_field: None,
                    flexible: false,
                    next: position_after(context, tag, position + group.count),
                }));
            }
            member_part(context, tag, offset, position).map(Some)
        }
        _ => Ok(None),
    }
}
