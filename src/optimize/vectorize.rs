//! Loop vectorization.
//!
//! A loop with one basic block of straight-line work is evaluated
//! symbolically for one iteration. Values either advance linearly (indices
//! and addresses), form a graph of lane-wise operations, or accumulate a
//! reduction. If everything has a vector form, a vector loop is placed in
//! front of the original one, which then finishes the remaining iterations.
//! Trip counts, wraparound and overlapping memory are tested at run time, and
//! the vector loop is skipped when a test fails.
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::backend::common::AliasedVars;
use crate::backend::simd::{Lanes, Sink};
use crate::types::{
    Arch, CType, TackyBinaryOp as B, TackyInstr as I, TackyProgram, TackyTopLevel, TackyUnaryOp,
    TackyVal as V,
};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

/// More registers than this per value would leave too few for the rest.
const MAX_REGISTERS_PER_VALUE: i32 = 8;
const MAX_RUNTIME_CHECKS: usize = 10;

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Floating sums may be evaluated in any order (`-ffast-math`).
    pub reassociate: bool,
    /// Signed overflow wraps (`-fwrapv`).
    pub wrapv: bool,
}

pub(crate) fn run(
    program: &mut TackyProgram,
    arch: Arch,
    volatile: Option<&HashSet<String>>,
    options: Options,
) {
    if !matches!(arch, Arch::AArch64 | Arch::X86_64) {
        return;
    }
    let mut counter = 0;
    for item in &mut program.top_level {
        let TackyTopLevel::Function(f) = item else {
            continue;
        };
        // A cast can specify volatile on a single dereference without a
        // volatile declaration. Keep the source-level exclusion as well.
        if volatile.is_some_and(|names| names.contains(&f.name)) {
            continue;
        }
        if !f.body.iter().any(|i| {
            matches!(
                i,
                I::Load {
                    volatile: false,
                    ..
                } | I::Store {
                    volatile: false,
                    ..
                }
            )
        }) {
            continue;
        }
        let mut found = Vec::new();
        {
            let aliases = AliasedVars::new(&f.body, &program.global_vars);
            let mut label_uses: HashMap<&str, usize> = HashMap::new();
            for instr in &f.body {
                if let I::Jump(l) | I::JumpIfZero(_, l) | I::JumpIfNotZero(_, l) = instr {
                    *label_uses.entry(l).or_default() += 1;
                }
                if let I::LoadLabelAddress(l, _) = instr {
                    *label_uses.entry(l).or_default() += 1;
                }
            }
            let uses = count_reads(&f.body);
            for (pos, instr) in f.body.iter().enumerate() {
                let I::Label(header) = instr else {
                    continue;
                };
                let Some(shape) = Shape::find(&f.body[pos + 1..], header, &label_uses) else {
                    continue;
                };
                let context = Context {
                    body: &f.body,
                    header: pos,
                    range: pos + 1..pos + 1 + shape.len,
                    types: &program.symbol_types,
                    globals: &program.global_vars,
                    aliases: &aliases,
                    uses: &uses,
                    arch,
                    options,
                };
                let mut fresh = Fresh {
                    counter,
                    types: Vec::new(),
                    out: Vec::new(),
                };
                if let Some(prefix) = vectorize(&context, &shape, header, &mut fresh) {
                    counter = fresh.counter;
                    found.push((pos, prefix, fresh.types));
                }
            }
        }
        for (pos, prefix, types) in found.into_iter().rev() {
            f.body.splice(pos..pos, prefix);
            program.symbol_types.extend(types);
        }
    }
}

/// How often each variable is read in some code.
fn count_reads(body: &[I]) -> HashMap<String, usize> {
    let mut reads: HashMap<String, usize> = HashMap::new();
    for instr in body {
        for_each_instr_source_var(instr, |name| match reads.get_mut(name) {
            Some(count) => *count += 1,
            None => {
                reads.insert(name.to_string(), 1);
            }
        });
    }
    reads
}

/// The instructions between a loop's header label and its back edge.
struct Shape {
    /// Instructions after the label, including the back edge.
    len: usize,
    /// Position of the test that ends the loop.
    test: usize,
    /// The loop goes on when the tested value is nonzero.
    on_nonzero: bool,
}

impl Shape {
    fn find(rest: &[I], header: &str, label_uses: &HashMap<&str, usize>) -> Option<Self> {
        let mut test = None;
        for (at, instr) in rest.iter().enumerate().take(200) {
            match instr {
                I::Label(l) if label_uses.contains_key(l.as_str()) => return None,
                I::Jump(l) => {
                    let (test, on_nonzero) = test?;
                    return (l == header).then_some(Self {
                        len: at + 1,
                        test,
                        on_nonzero,
                    });
                }
                I::JumpIfNotZero(_, l) | I::JumpIfZero(_, l) => {
                    let nonzero = matches!(instr, I::JumpIfNotZero(..));
                    if l == header {
                        return test.is_none().then_some(Self {
                            len: at + 1,
                            test: at,
                            on_nonzero: nonzero,
                        });
                    }
                    if test.replace((at, !nonzero)).is_some() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        None
    }
}

struct Context<'a> {
    body: &'a [I],
    header: usize,
    range: std::ops::Range<usize>,
    types: &'a IndexMap<String, CType>,
    globals: &'a HashSet<String>,
    aliases: &'a AliasedVars<'a>,
    uses: &'a HashMap<String, usize>,
    arch: Arch,
    options: Options,
}

impl Context<'_> {
    fn type_of(&self, name: &str) -> CType {
        self.types.get(name).copied().unwrap_or(CType::Int)
    }

    /// The constant `name` was set to on the way into the loop.
    fn initial_constant(&self, name: &str) -> Option<V> {
        for instr in self.body[..self.header].iter().rev() {
            match instr {
                I::Copy {
                    src: V::Constant(c),
                    dst: V::Var(dst),
                } if dst == name => return Some(V::Constant(wrap(*c, self.type_of(name)))),
                I::Copy { dst, .. } | I::GetAddress { dst, .. } if *dst != V::Var(name.into()) => {}
                I::SourceLine(_) | I::Nop => {}
                _ => return None,
            }
        }
        None
    }
}

/// `value` as an integer type holds it.
fn wrap(value: i64, ty: CType) -> i64 {
    let bits = 64 - 8 * ty.size().clamp(1, 8);
    if ty.is_signed() {
        value << bits >> bits
    } else {
        ((value as u64) << bits >> bits) as i64
    }
}

/// Collects new instructions and the types of their temporaries.
struct Fresh {
    counter: usize,
    types: Vec<(String, CType)>,
    out: Vec<I>,
}

impl Sink for Fresh {
    fn temp(&mut self, ty: CType) -> V {
        let name = format!("__rnqcc_tmp.vector.{}", self.counter);
        self.counter += 1;
        self.types.push((name.clone(), ty));
        V::Var(name)
    }

    fn emit(&mut self, instr: I) {
        self.out.push(instr);
    }
}

impl Fresh {
    fn binary(&mut self, op: B, left: V, right: V, ty: CType) -> V {
        let dst = self.temp(ty);
        self.out.push(I::Binary {
            op,
            left,
            right,
            dst: dst.clone(),
        });
        dst
    }
}

/// `start + step * iteration`; `start` is available ahead of the loop.
#[derive(Debug, Clone)]
struct Linear {
    start: V,
    /// None for a constant, which takes the type of its use.
    ty: Option<CType>,
    step: i64,
}

#[derive(Debug, Clone)]
enum Value {
    Linear(Linear),
    Compare(B, Linear, Linear),
    Node(usize),
    /// A reduction after so many of its updates in this iteration.
    Partial(usize, usize),
}

#[derive(Debug, Clone)]
enum Op {
    Load(usize),
    Linear(Linear),
    /// The same bits as another type of equal size.
    Same(usize),
    Binary(B, usize, usize),
    WideningMul(usize, usize),
    Shift(bool, usize, i64),
    Extend(usize),
    Truncate(usize),
    Convert(usize),
    Negate(usize),
}

struct Node {
    op: Op,
    ty: CType,
}

struct Reduction {
    name: String,
    ty: CType,
    op: Option<B>,
    updates: usize,
}

enum Event {
    Load(usize),
    Store(usize, usize),
    Accumulate(usize, B, usize),
}

struct Stream {
    start: V,
    size: i32,
}

struct Evaluator<'a> {
    cx: &'a Context<'a>,
    /// Preheader code, with one name for each distinct computation.
    pre: &'a mut Fresh,
    numbering: HashMap<String, V>,
    env: HashMap<String, Value>,
    steps: HashMap<String, i64>,
    defined: HashSet<String>,
    nodes: Vec<Node>,
    reductions: Vec<Reduction>,
    events: Vec<Event>,
    streams: Vec<Stream>,
    /// Zero-extended 32-bit values that must not wrap around.
    no_wrap: Vec<Linear>,
    /// Memory-resident variables taken as unchanging.
    memory_invariants: HashSet<String>,
}

fn is_lane_type(ty: CType) -> bool {
    !matches!(
        ty,
        CType::Struct
            | CType::Void
            | CType::LongDouble
            | CType::Int128
            | CType::UInt128
            | CType::Vector128
            | CType::Vector256
    )
}

fn unsigned_type(size: i32) -> CType {
    match size {
        1 => CType::UChar,
        2 => CType::UShort,
        4 => CType::UInt,
        _ => CType::ULong,
    }
}

fn is_modular(op: &B) -> bool {
    matches!(
        op,
        B::Add | B::Sub | B::Mul | B::BitwiseAnd | B::BitwiseOr | B::BitwiseXor
    )
}

/// Find variables that each iteration advances by a constant.
fn induction_steps(cx: &Context<'_>) -> (HashMap<String, i64>, HashSet<String>) {
    let mut known: HashMap<String, Option<(String, i64)>> = HashMap::new();
    let mut exposed = HashSet::new();
    for instr in &cx.body[cx.range.clone()] {
        for_each_instr_source_var(instr, |name| {
            if !known.contains_key(name) {
                exposed.insert(name.to_string());
            }
        });
        let offset = |val: &V, known: &HashMap<String, Option<(String, i64)>>| match val {
            V::Var(name) => known
                .get(name)
                .cloned()
                .unwrap_or_else(|| Some((name.clone(), 0))),
            _ => None,
        };
        let moved = |base: Option<(String, i64)>, by: Option<i64>| {
            let (root, at) = base?;
            Some((root, at.checked_add(by?)?))
        };
        let next = match instr {
            I::Copy { src, .. } => offset(src, &known),
            I::Binary {
                op: B::Add,
                left,
                right: V::Constant(c),
                ..
            }
            | I::Binary {
                op: B::Add,
                left: V::Constant(c),
                right: left,
                ..
            } => moved(offset(left, &known), Some(*c)),
            I::Binary {
                op: B::Sub,
                left,
                right: V::Constant(c),
                ..
            } => moved(offset(left, &known), c.checked_neg()),
            I::AddPtr {
                ptr,
                index: V::Constant(c),
                scale,
                ..
            } => moved(offset(ptr, &known), c.checked_mul(*scale)),
            _ => None,
        };
        for_each_instr_defined_var(instr, |name| {
            known.insert(name.to_string(), None);
        });
        if let Some(name) = defined_name(instr) {
            known.insert(name, next);
        }
    }
    let defined = known.keys().cloned().collect();
    let steps = known
        .into_iter()
        .filter_map(|(name, value)| {
            let (root, step) = value?;
            let ty = cx.type_of(&name);
            (root == name && step != 0 && exposed.contains(&name) && !ty.is_floating())
                .then_some((name, step))
        })
        .collect();
    (steps, defined)
}

fn defined_name(instr: &I) -> Option<String> {
    let mut found = None;
    for_each_instr_defined_var(instr, |name| found = Some(name.to_string()));
    found
}

impl Evaluator<'_> {
    /// Run a pure instruction ahead of the loop, reusing an equal one.
    fn hoist(&mut self, ty: CType, make: impl Fn(V) -> I) -> V {
        let folded = match make(V::Constant(0)) {
            I::SignExtend {
                src: V::Constant(c),
                ..
            }
            | I::Truncate {
                src: V::Constant(c),
                ..
            }
            | I::Copy {
                src: V::Constant(c),
                ..
            } if !ty.is_floating() => Some(V::Constant(wrap(c, ty))),
            I::Binary {
                op,
                left: V::Constant(a),
                right: V::Constant(b),
                ..
            } if !ty.is_floating() => match op {
                B::Add => Some(V::Constant(wrap(a.wrapping_add(b), ty))),
                B::Sub => Some(V::Constant(wrap(a.wrapping_sub(b), ty))),
                B::Mul => Some(V::Constant(wrap(a.wrapping_mul(b), ty))),
                _ => None,
            },
            I::AddPtr {
                ptr: ptr @ V::Var(_),
                index: V::Constant(0),
                ..
            } => Some(ptr),
            _ => None,
        };
        if let Some(value) = folded {
            return value;
        }
        let key = format!("{ty:?} {:?}", make(V::Constant(0)));
        if let Some(value) = self.numbering.get(&key) {
            return value.clone();
        }
        let dst = self.pre.temp(ty);
        self.pre.emit(make(dst.clone()));
        self.numbering.insert(key, dst.clone());
        dst
    }

    fn value(&mut self, val: &V) -> Option<Value> {
        let name = match val {
            V::Var(name) => name,
            V::Constant(_) | V::DoubleConstant(_) => {
                return Some(Value::Linear(Linear {
                    start: val.clone(),
                    ty: None,
                    step: 0,
                }))
            }
            _ => return None,
        };
        if let Some(value) = self.env.get(name) {
            return Some(value.clone());
        }
        let ty = self.cx.type_of(name);
        if !is_lane_type(ty) {
            return None;
        }
        if self.defined.contains(name) {
            if let Some(&step) = self.steps.get(name) {
                let start = self.cx.initial_constant(name);
                return Some(Value::Linear(Linear {
                    start: start.unwrap_or_else(|| val.clone()),
                    ty: Some(ty),
                    step,
                }));
            }
            // Read before it is written: only a reduction carries over.
            let index = self.reductions.len();
            self.reductions.push(Reduction {
                name: name.clone(),
                ty,
                op: None,
                updates: 0,
            });
            let value = Value::Partial(index, 0);
            self.env.insert(name.clone(), value.clone());
            return Some(value);
        }
        if self.cx.aliases.contains(name) {
            self.memory_invariants.insert(name.clone());
        }
        Some(Value::Linear(Linear {
            start: val.clone(),
            ty: Some(ty),
            step: 0,
        }))
    }

    fn linear(&mut self, val: &V) -> Option<Linear> {
        match self.value(val)? {
            Value::Linear(linear) => Some(linear),
            _ => None,
        }
    }

    fn add_node(&mut self, op: Op, ty: CType) -> usize {
        self.nodes.push(Node { op, ty });
        self.nodes.len() - 1
    }

    /// The value as lanes of type `ty`.
    fn node(&mut self, value: Value, ty: CType) -> Option<usize> {
        match value {
            Value::Node(node) => {
                let known = self.nodes[node].ty;
                if known == ty {
                    return Some(node);
                }
                (known.size() == ty.size() && known.is_floating() == ty.is_floating())
                    .then(|| self.add_node(Op::Same(node), ty))
            }
            Value::Linear(linear) => {
                let fits = match linear.ty {
                    Some(known) => {
                        known.size() == ty.size() && known.is_floating() == ty.is_floating()
                    }
                    None => ty.is_floating() == matches!(linear.start, V::DoubleConstant(_)),
                };
                (fits && (linear.step == 0 || !ty.is_floating()))
                    .then(|| self.add_node(Op::Linear(linear), ty))
            }
            Value::Compare(..) | Value::Partial(..) => None,
        }
    }

    fn type_of(&self, val: &V) -> CType {
        match val {
            V::Var(name) => self.cx.type_of(name),
            V::DoubleConstant(_) => CType::Double,
            V::Constant(c) if i32::try_from(*c).is_ok() => CType::Int,
            _ => CType::Long,
        }
    }

    /// An equivalent node of a narrower type, if the operands allow one.
    fn narrow(&mut self, node: usize, ty: CType, depth: usize) -> Option<usize> {
        if depth > 8 {
            return None;
        }
        match self.nodes[node].op.clone() {
            Op::Same(inner) => self.narrow(inner, ty, depth + 1),
            Op::Extend(inner) => {
                let from = self.nodes[inner].ty;
                match from.size().cmp(&ty.size()) {
                    std::cmp::Ordering::Equal => self.node(Value::Node(inner), ty),
                    std::cmp::Ordering::Less => {
                        let wide = if from.is_signed() {
                            CType::Int
                        } else {
                            CType::UInt
                        };
                        let wide = match (ty.size(), wide) {
                            (2, CType::Int) => CType::Short,
                            (2, _) => CType::UShort,
                            (_, wide) => wide,
                        };
                        let node = self.add_node(Op::Extend(inner), wide);
                        self.node(Value::Node(node), ty)
                    }
                    std::cmp::Ordering::Greater => Some(self.add_node(Op::Truncate(inner), ty)),
                }
            }
            Op::Linear(linear) if linear.step == 0 => match linear.start {
                V::Constant(c) => {
                    let bits = 64 - 8 * ty.size();
                    Some(self.add_node(
                        Op::Linear(Linear {
                            start: V::Constant(c << bits >> bits),
                            ty: None,
                            step: 0,
                        }),
                        ty,
                    ))
                }
                src => {
                    let start = self.hoist(ty, |dst| I::Truncate {
                        src: src.clone(),
                        dst,
                    });
                    Some(self.add_node(
                        Op::Linear(Linear {
                            start,
                            ty: Some(ty),
                            step: 0,
                        }),
                        ty,
                    ))
                }
            },
            Op::Binary(op, a, b) if is_modular(&op) => {
                // SSE2 has no byte multiply.
                if op == B::Mul && ty.size() == 1 && self.cx.arch != Arch::AArch64 {
                    return None;
                }
                let a = self.narrow(a, ty, depth + 1)?;
                let b = self.narrow(b, ty, depth + 1)?;
                Some(self.add_node(Op::Binary(op, a, b), ty))
            }
            Op::WideningMul(a, b) if self.nodes[a].ty.size() == ty.size() => {
                if ty.size() == 1 && self.cx.arch != Arch::AArch64 {
                    return None;
                }
                let a = self.node(Value::Node(a), ty)?;
                let b = self.node(Value::Node(b), ty)?;
                Some(self.add_node(Op::Binary(B::Mul, a, b), ty))
            }
            Op::Shift(true, a, count) if count < i64::from(ty.size()) * 8 => {
                if ty.size() == 1 && self.cx.arch != Arch::AArch64 {
                    return None;
                }
                let a = self.narrow(a, ty, depth + 1)?;
                Some(self.add_node(Op::Shift(true, a, count), ty))
            }
            Op::Shift(false, a, count) if count < i64::from(ty.size()) * 8 => {
                // Bits shifted in from above must be known.
                let Op::Extend(inner) = self.nodes[a].op else {
                    return None;
                };
                let from = self.nodes[inner].ty;
                if from.size() != ty.size()
                    || (ty.size() == 1 && self.cx.arch != Arch::AArch64)
                    || (self.cx.arch != Arch::AArch64 && ty.size() == 8)
                {
                    return None;
                }
                let node = self.add_node(Op::Shift(false, inner, count), from);
                self.node(Value::Node(node), ty)
            }
            _ => None,
        }
    }

    fn binary(&mut self, op: &B, left: &V, right: &V, ty: CType) -> Option<Value> {
        let l = self.value(left)?;
        let r = self.value(right)?;
        if matches!(
            op,
            B::Equal | B::NotEqual | B::LessThan | B::LessEqual | B::GreaterThan | B::GreaterEqual
        ) {
            let (Value::Linear(l), Value::Linear(r)) = (l, r) else {
                return None;
            };
            return Some(Value::Compare(op.clone(), l, r));
        }
        if !is_lane_type(ty) {
            return None;
        }
        if let (Value::Linear(l), Value::Linear(r)) = (&l, &r) {
            let step = match (op, &l.start, &r.start) {
                _ if l.step == 0 && r.step == 0 => {
                    (!matches!(op, B::Div | B::Mod) || ty.is_floating()).then_some(0)
                }
                (B::Add, ..) => l.step.checked_add(r.step),
                (B::Sub, ..) => l.step.checked_sub(r.step),
                (B::Mul, _, V::Constant(c)) if r.step == 0 => l.step.checked_mul(*c),
                (B::Mul, V::Constant(c), _) if l.step == 0 => r.step.checked_mul(*c),
                (B::ShiftLeft, _, V::Constant(c)) if r.step == 0 && (0..31).contains(c) => {
                    l.step.checked_mul(1 << c)
                }
                _ => None,
            };
            if let Some(step) = step {
                let start = self.hoist(ty, |dst| I::Binary {
                    op: op.clone(),
                    left: l.start.clone(),
                    right: r.start.clone(),
                    dst,
                });
                return Some(Value::Linear(Linear {
                    start,
                    ty: Some(ty),
                    step,
                }));
            }
        }
        for (partial, other, first) in [(&l, &r, true), (&r, &l, false)] {
            let Value::Partial(index, version) = *partial else {
                continue;
            };
            let reduction = &mut self.reductions[index];
            let class = match op {
                B::Add => B::Add,
                B::Sub if first => B::Add,
                B::Mul | B::BitwiseAnd | B::BitwiseOr | B::BitwiseXor => op.clone(),
                _ => return None,
            };
            if reduction.updates != version
                || reduction.ty != ty
                || ty.size() < 4
                || (ty.is_floating() && !self.cx.options.reassociate)
                || reduction.op.as_ref().is_some_and(|known| *known != class)
            {
                return None;
            }
            reduction.op = Some(class);
            reduction.updates += 1;
            let node = self.node(other.clone(), ty)?;
            self.events.push(Event::Accumulate(index, op.clone(), node));
            return Some(Value::Partial(index, version + 1));
        }
        if matches!(op, B::ShiftLeft | B::ShiftRight) {
            let Value::Linear(Linear {
                start: V::Constant(count),
                step: 0,
                ..
            }) = r
            else {
                return None;
            };
            let from = self.type_of(left);
            if from.size() != ty.size() || !(0..i64::from(ty.size()) * 8).contains(&count) {
                return None;
            }
            let a = self.node(l, from)?;
            let shifted = self.add_node(Op::Shift(*op == B::ShiftLeft, a, count), from);
            return Some(Value::Node(self.node(Value::Node(shifted), ty)?));
        }
        if !(is_modular(op) || (*op == B::Div && ty.is_floating())) {
            return None;
        }
        let a = self.node(l, ty)?;
        let b = self.node(r, ty)?;
        if *op == B::Mul && !ty.is_floating() {
            if let Some(node) = self.widening_mul(a, b, ty) {
                return Some(Value::Node(node));
            }
        }
        Some(Value::Node(self.add_node(Op::Binary(op.clone(), a, b), ty)))
    }

    /// Multiply narrow factors directly instead of widening them first.
    fn widening_mul(&mut self, a: usize, b: usize, ty: CType) -> Option<usize> {
        let (Op::Extend(a), Op::Extend(b)) = (&self.nodes[a].op, &self.nodes[b].op) else {
            return None;
        };
        let (a, b) = (*a, *b);
        let [from, other] = [a, b].map(|n| self.nodes[n].ty);
        if from.size() != other.size() || from.is_signed() != other.is_signed() {
            return None;
        }
        if from.size() == 4 && self.cx.arch != Arch::AArch64 {
            return None;
        }
        if from.size() * 2 == ty.size() {
            return Some(self.add_node(Op::WideningMul(a, b), ty));
        }
        let product = match (from.size(), from.is_signed()) {
            (1, true) => CType::Short,
            (1, false) => CType::UShort,
            (2, true) => CType::Int,
            (2, false) => CType::UInt,
            _ => return None,
        };
        let node = self.add_node(Op::WideningMul(a, b), product);
        Some(self.add_node(Op::Extend(node), ty))
    }

    fn extend(&mut self, src: &V, ty: CType, signed: bool) -> Option<Value> {
        let from = self.type_of(src);
        if from.is_floating() || ty.is_floating() || from.size() > ty.size() {
            return None;
        }
        match self.value(src)? {
            Value::Linear(linear) => {
                if linear.step != 0 && from.size() < ty.size() {
                    if from.size() != 4 {
                        return None;
                    }
                    if self.cx.options.wrapv && signed {
                        return None;
                    }
                }
                let start = self.hoist(ty, |dst| {
                    let src = linear.start.clone();
                    if let (V::Constant(c), false) = (&src, signed) {
                        let src = V::Constant(wrap(*c, unsigned_type(from.size())));
                        I::Copy { src, dst }
                    } else if signed {
                        I::SignExtend { src, dst }
                    } else {
                        I::ZeroExtend { src, dst }
                    }
                });
                let wide = Linear {
                    start,
                    ty: Some(ty),
                    step: linear.step,
                };
                if linear.step != 0 && !signed && from.size() < ty.size() {
                    self.no_wrap.push(wide.clone());
                }
                Some(Value::Linear(wide))
            }
            value @ Value::Node(_) => {
                let narrow = match (from.size(), signed) {
                    (1, true) => CType::SChar,
                    (1, false) => CType::UChar,
                    (2, true) => CType::Short,
                    (2, false) => CType::UShort,
                    (4, true) => CType::Int,
                    (4, false) => CType::UInt,
                    _ => ty,
                };
                let node = self.node(value, narrow)?;
                if from.size() == ty.size() {
                    return Some(Value::Node(self.node(Value::Node(node), ty)?));
                }
                Some(Value::Node(self.add_node(Op::Extend(node), ty)))
            }
            _ => None,
        }
    }

    fn convert(
        &mut self,
        src: &V,
        ty: CType,
        unsigned: bool,
        make: impl Fn(V, V) -> I,
    ) -> Option<Value> {
        let mut from = self.type_of(src);
        let mut value = self.value(src)?;
        if let Value::Linear(linear) = &value {
            if linear.step == 0 {
                let start = self.hoist(ty, |dst| make(linear.start.clone(), dst));
                return Some(Value::Linear(Linear {
                    start,
                    ty: Some(ty),
                    step: 0,
                }));
            }
        }
        if !from.is_floating() && from.size() < 4 {
            let signed = from.is_signed();
            let node = self.node(value, from)?;
            from = if signed { CType::Int } else { CType::UInt };
            value = Value::Node(self.add_node(Op::Extend(node), from));
            // Both signs represent every value of the narrower type.
            from = CType::Int;
        } else if !from.is_floating() {
            from = match (from.size(), unsigned) {
                (4, false) => CType::Int,
                (4, true) => CType::UInt,
                (_, false) => CType::Long,
                (_, true) => CType::ULong,
            };
        }
        if ty.size() < 4 {
            return None;
        }
        let node = self.node(value, from)?;
        Some(Value::Node(self.add_node(Op::Convert(node), ty)))
    }

    fn stream(&mut self, pointer: &V, size: i32) -> Option<usize> {
        let linear = self.linear(pointer)?;
        if linear.step != i64::from(size) {
            return None;
        }
        self.streams.push(Stream {
            start: linear.start,
            size,
        });
        Some(self.streams.len() - 1)
    }

    fn step(&mut self, instr: &I) -> Option<()> {
        let dst_type = defined_name(instr).map(|name| self.cx.type_of(&name));
        let value = match instr {
            I::SourceLine(_) | I::Nop | I::Label(_) => return Some(()),
            I::Copy { src, .. } => {
                let ty = dst_type?;
                match self.value(src)? {
                    Value::Linear(linear) if linear.ty == Some(ty) => Value::Linear(linear),
                    Value::Linear(linear) => {
                        let from = self.type_of(src);
                        if linear.step != 0 && from.size() != ty.size() {
                            return None;
                        }
                        let start = self.hoist(ty, |dst| I::Copy {
                            src: linear.start.clone(),
                            dst,
                        });
                        Value::Linear(Linear {
                            start,
                            ty: Some(ty),
                            step: linear.step,
                        })
                    }
                    value @ Value::Node(_) => Value::Node(self.node(value, ty)?),
                    value => (self.type_of(src) == ty).then_some(value)?,
                }
            }
            I::Binary {
                op, left, right, ..
            } => self.binary(op, left, right, dst_type?)?,
            I::Unary { op, src, .. } => {
                let ty = dst_type?;
                if self.type_of(src).size() != ty.size() || !is_lane_type(ty) {
                    return None;
                }
                match (op, self.value(src)?) {
                    (TackyUnaryOp::Negate | TackyUnaryOp::Complement, Value::Linear(linear)) => {
                        let start = self.hoist(ty, |dst| I::Unary {
                            op: op.clone(),
                            src: linear.start.clone(),
                            dst,
                        });
                        Value::Linear(Linear {
                            start,
                            ty: Some(ty),
                            step: linear.step.checked_neg()?,
                        })
                    }
                    (TackyUnaryOp::Negate, value) => {
                        let node = self.node(value, ty)?;
                        Value::Node(self.add_node(Op::Negate(node), ty))
                    }
                    (TackyUnaryOp::Complement, value) => {
                        let node = self.node(value, ty)?;
                        let ones = Value::Linear(Linear {
                            start: V::Constant(-1),
                            ty: None,
                            step: 0,
                        });
                        let ones = self.node(ones, ty)?;
                        Value::Node(self.add_node(Op::Binary(B::BitwiseXor, node, ones), ty))
                    }
                    _ => return None,
                }
            }
            I::SignExtend { src, .. } => self.extend(src, dst_type?, true)?,
            I::ZeroExtend { src, .. } => self.extend(src, dst_type?, false)?,
            I::Truncate { src, .. } => {
                let ty = dst_type?;
                let from = self.type_of(src);
                if ty.is_floating() || from.is_floating() || !is_lane_type(ty) {
                    return None;
                }
                match self.value(src)? {
                    Value::Linear(linear) => {
                        let start = self.hoist(ty, |dst| I::Truncate {
                            src: linear.start.clone(),
                            dst,
                        });
                        Value::Linear(Linear {
                            start,
                            ty: Some(ty),
                            step: linear.step,
                        })
                    }
                    value => {
                        let node = self.node(value, from)?;
                        if from.size() == ty.size() {
                            Value::Node(self.node(Value::Node(node), ty)?)
                        } else if let Some(narrow) = self.narrow(node, ty, 0) {
                            Value::Node(narrow)
                        } else {
                            Value::Node(self.add_node(Op::Truncate(node), ty))
                        }
                    }
                }
            }
            I::IntToDouble { src, .. } => self.convert(src, dst_type?, false, |src, dst| {
                I::IntToDouble { src, dst }
            })?,
            I::IntToFloat { src, .. } => {
                self.convert(src, dst_type?, false, |src, dst| I::IntToFloat { src, dst })?
            }
            I::UIntToDouble { src, .. } => self.convert(src, dst_type?, true, |src, dst| {
                I::UIntToDouble { src, dst }
            })?,
            I::UIntToFloat { src, .. } => {
                self.convert(src, dst_type?, true, |src, dst| I::UIntToFloat { src, dst })?
            }
            I::FloatToDouble { src, .. } => self.convert(src, dst_type?, false, |src, dst| {
                I::FloatToDouble { src, dst }
            })?,
            I::DoubleToFloat { src, .. } => self.convert(src, dst_type?, false, |src, dst| {
                I::DoubleToFloat { src, dst }
            })?,
            I::DoubleToInt { src, .. } => self.convert(src, dst_type?, false, |src, dst| {
                I::DoubleToInt { src, dst }
            })?,
            I::FloatToInt { src, .. } => {
                self.convert(src, dst_type?, false, |src, dst| I::FloatToInt { src, dst })?
            }
            I::GetAddress { src, .. } => {
                let start = self.hoist(CType::Pointer, |dst| I::GetAddress {
                    src: src.clone(),
                    dst,
                });
                Value::Linear(Linear {
                    start,
                    ty: Some(CType::Pointer),
                    step: 0,
                })
            }
            I::AddPtr {
                ptr, index, scale, ..
            } => {
                let base = self.linear(ptr)?;
                let index = self.linear(index)?;
                let step = index
                    .step
                    .checked_mul(*scale)
                    .and_then(|step| step.checked_add(base.step))?;
                let start = self.hoist(CType::Pointer, |dst| I::AddPtr {
                    ptr: base.start.clone(),
                    index: index.start.clone(),
                    scale: *scale,
                    dst,
                });
                Value::Linear(Linear {
                    start,
                    ty: Some(CType::Pointer),
                    step,
                })
            }
            I::Load {
                volatile: false,
                src_ptr,
                ..
            } => {
                let ty = dst_type?;
                if !is_lane_type(ty) {
                    return None;
                }
                let stream = self.stream(src_ptr, ty.size())?;
                let node = self.add_node(Op::Load(stream), ty);
                self.events.push(Event::Load(node));
                Value::Node(node)
            }
            I::Store {
                volatile: false,
                src,
                dst_ptr,
            } => {
                let ty = self.type_of(src);
                if !is_lane_type(ty) {
                    return None;
                }
                let value = self.value(src)?;
                let node = self.node(value, ty)?;
                let stream = self.stream(dst_ptr, ty.size())?;
                self.events.push(Event::Store(stream, node));
                return Some(());
            }
            _ => return None,
        };
        self.env.insert(defined_name(instr)?, value);
        Some(())
    }

    /// The object an address points into, if it is certain.
    fn object(&self, address: &V, depth: usize) -> Option<String> {
        let V::Var(name) = address else {
            return None;
        };
        let find = |body: &[I]| {
            let mut defs = body
                .iter()
                .filter(|i| defined_name(i).as_deref() == Some(name));
            let def = defs.next()?.clone();
            defs.next().is_none().then_some(def)
        };
        if self.cx.aliases.contains(name) || depth > 8 {
            return None;
        }
        match find(&self.pre.out).or_else(|| find(self.cx.body))? {
            I::GetAddress {
                src: V::Var(object),
                ..
            } => Some(object),
            I::AddPtr { ptr, .. } => self.object(&ptr, depth + 1),
            I::Copy { src, .. } => self.object(&src, depth + 1),
            _ => None,
        }
    }
}

/// The value at which the loop stops, as the number of iterations that pass.
fn trip_count(
    pre: &mut Fresh,
    cx: &Context<'_>,
    test: Value,
    shape: &Shape,
    skip: &str,
) -> Option<V> {
    let (mut op, mut a, mut b) = match test {
        Value::Compare(op, a, b) => (op, a, b),
        Value::Linear(linear) if !linear.ty?.is_floating() => (
            B::NotEqual,
            linear.clone(),
            Linear {
                start: V::Constant(0),
                ty: linear.ty,
                step: 0,
            },
        ),
        _ => return None,
    };
    if !shape.on_nonzero {
        op = match op {
            B::Equal => B::NotEqual,
            B::NotEqual => B::Equal,
            B::LessThan => B::GreaterEqual,
            B::LessEqual => B::GreaterThan,
            B::GreaterThan => B::LessEqual,
            B::GreaterEqual => B::LessThan,
            _ => return None,
        };
    }
    if a.step == 0 {
        std::mem::swap(&mut a, &mut b);
        op = mirrored(&op);
    }
    let ty = a.ty?;
    if b.step != 0 || a.step == 0 || b.ty.is_some_and(|other| other != ty) || ty.size() < 4 {
        return None;
    }
    for bound in [&mut a.start, &mut b.start] {
        if let V::Constant(c) = bound {
            *c = wrap(*c, ty);
        }
    }
    let up = a.step > 0;
    let distance = a.step.checked_abs()?;
    let strict = match (&op, up) {
        (B::LessThan, true) | (B::GreaterThan, false) | (B::NotEqual, _) => true,
        (B::LessEqual, true) | (B::GreaterEqual, false) => false,
        _ => return None,
    };
    if distance.count_ones() != 1 || (cx.options.wrapv && ty.is_signed()) {
        return None;
    }
    let (low, high) = if up {
        (a.start.clone(), b.start.clone())
    } else {
        (b.start.clone(), a.start.clone())
    };
    if let (V::Constant(low), V::Constant(high)) = (&low, &high) {
        let gap = high.checked_sub(*low)?;
        if gap < 0 {
            return None;
        }
        let count = if strict {
            (gap + distance - 1) / distance
        } else {
            gap / distance + 1
        };
        return Some(V::Constant(count));
    }
    if op == B::NotEqual {
        if ty.size() == 4 && !ty.is_signed() {
            // The distance is exact even if the counter wraps around.
            let gap = pre.binary(B::Sub, high, low, ty);
            let wide = pre.temp(CType::Long);
            pre.emit(I::ZeroExtend {
                src: gap,
                dst: wide.clone(),
            });
            return Some(divide(pre, wide, distance));
        }
    } else {
        // Constants go on the right, where they take the other type.
        let (left, right) = (a.start.clone(), b.start.clone());
        let passes = if matches!(left, V::Constant(_)) {
            pre.binary(mirrored(&op), right, left, CType::Int)
        } else {
            pre.binary(op.clone(), left, right, CType::Int)
        };
        pre.emit(I::JumpIfZero(passes, skip.to_string()));
    }
    let [low, high] = [low, high].map(|bound| {
        if matches!(bound, V::Constant(_)) {
            return bound;
        }
        let wide = pre.temp(CType::Long);
        let (src, dst) = (bound, wide.clone());
        pre.emit(if ty.size() == 8 {
            I::Copy { src, dst }
        } else if ty.is_signed() {
            I::SignExtend { src, dst }
        } else {
            I::ZeroExtend { src, dst }
        });
        wide
    });
    let gap = if low == V::Constant(0) {
        high
    } else {
        pre.binary(B::Sub, high, low, CType::Long)
    };
    if strict {
        let rounded = if distance == 1 || op == B::NotEqual {
            gap
        } else {
            pre.binary(B::Add, gap, V::Constant(distance - 1), CType::Long)
        };
        return Some(divide(pre, rounded, distance));
    }
    let whole = divide(pre, gap, distance);
    Some(pre.binary(B::Add, whole, V::Constant(1), CType::Long))
}

/// The comparison that holds with its operands exchanged.
fn mirrored(op: &B) -> B {
    match op {
        B::LessThan => B::GreaterThan,
        B::LessEqual => B::GreaterEqual,
        B::GreaterThan => B::LessThan,
        B::GreaterEqual => B::LessEqual,
        op => op.clone(),
    }
}

fn divide(pre: &mut Fresh, value: V, by: i64) -> V {
    if by == 1 {
        return value;
    }
    pre.binary(
        B::ShiftRight,
        value,
        V::Constant(i64::from(by.trailing_zeros())),
        CType::Long,
    )
}

/// Emits the vector form of each node when it is first needed.
struct Emitter<'a> {
    arch: Arch,
    lanes: i32,
    nodes: &'a [Node],
    values: Vec<Option<Vec<V>>>,
    /// Values computed once, ahead of the vector loop.
    pre: Fresh,
    code: Fresh,
    /// Vector inductions, advanced at the end of each vector iteration.
    latch: Vec<(V, V, CType)>,
}

impl Emitter<'_> {
    fn registers(&self, ty: CType) -> usize {
        (self.lanes * ty.size() / 16) as usize
    }

    fn select(&mut self) -> Lanes<'_> {
        Lanes {
            arch: self.arch,
            sink: &mut self.code,
        }
    }

    fn each(
        &mut self,
        node: usize,
        mut f: impl FnMut(&mut Lanes<'_>, &V) -> Option<V>,
    ) -> Option<Vec<V>> {
        let args = self.node(node)?;
        let mut lanes = self.select();
        args.iter().map(|arg| f(&mut lanes, arg)).collect()
    }

    fn ahead<T>(&mut self, f: impl FnOnce(&mut Lanes<'_>) -> Option<T>) -> Option<T> {
        // Names stay unique because both sinks share one counter.
        self.pre.counter = self.code.counter;
        let result = f(&mut Lanes {
            arch: self.arch,
            sink: &mut self.pre,
        });
        self.code.counter = self.pre.counter;
        result
    }

    fn linear(&mut self, linear: &Linear, ty: CType) -> Option<Vec<V>> {
        let count = self.registers(ty);
        let start = linear.start.clone();
        let first = self.ahead(|lanes| lanes.splat(&start, ty))?;
        if linear.step == 0 {
            return Some(vec![first; count]);
        }
        let size = ty.size();
        let per_register = i64::from(16 / size);
        let step = linear.step;
        let advance = step.wrapping_mul(i64::from(self.lanes));
        let advance = self.ahead(|lanes| lanes.splat(&V::Constant(advance), ty))?;
        let mask = u128::MAX >> (128 - 8 * size);
        (0..count as i64)
            .map(|register| {
                let offsets = (0..per_register).fold(0u128, |all, lane| {
                    let value = step.wrapping_mul(register * per_register + lane) as i128 as u128;
                    all | (value & mask) << (8 * size as i64 * lane)
                });
                let value = self.ahead(|lanes| {
                    let offsets = lanes.constant(offsets);
                    let start = lanes.binary(&B::Add, &first, &offsets, ty)?;
                    let value = lanes.sink.temp(CType::Vector128);
                    lanes.sink.emit(I::Copy {
                        src: start,
                        dst: value.clone(),
                    });
                    Some(value)
                })?;
                self.latch.push((value.clone(), advance.clone(), ty));
                Some(value)
            })
            .collect()
    }

    fn extend(
        &mut self,
        mut values: Vec<V>,
        mut size: i32,
        to: i32,
        signed: bool,
    ) -> Option<Vec<V>> {
        while size < to {
            let mut wide = Vec::with_capacity(values.len() * 2);
            for value in &values {
                wide.extend(self.select().extend(value, size, signed)?);
            }
            values = wide;
            size *= 2;
        }
        Some(values)
    }

    fn truncate(&mut self, mut values: Vec<V>, mut size: i32, to: i32) -> Option<Vec<V>> {
        while size > to {
            if !values.len().is_multiple_of(2) {
                return None;
            }
            let mut lanes = self.select();
            values = values
                .chunks(2)
                .map(|pair| lanes.truncate([&pair[0], &pair[1]], size))
                .collect::<Option<_>>()?;
            size /= 2;
        }
        Some(values)
    }

    fn node(&mut self, node: usize) -> Option<Vec<V>> {
        if let Some(values) = &self.values[node] {
            return Some(values.clone());
        }
        let ty = self.nodes[node].ty;
        let type_of = |node: usize| self.nodes[node].ty;
        let values = match &self.nodes[node].op {
            // Loads are emitted in their original order, before any use.
            Op::Load(_) => return None,
            Op::Linear(linear) => self.linear(linear, ty)?,
            Op::Same(inner) => self.node(*inner)?,
            Op::Binary(op, a, b) => {
                let a = self.node(*a)?;
                let b = self.node(*b)?;
                let mut lanes = self.select();
                a.iter()
                    .zip(&b)
                    .map(|(a, b)| lanes.binary(op, a, b, ty))
                    .collect::<Option<_>>()?
            }
            Op::WideningMul(a, b) => {
                let from = type_of(*a);
                let a = self.node(*a)?;
                let b = self.node(*b)?;
                let mut lanes = self.select();
                let mut wide = Vec::with_capacity(a.len() * 2);
                for (a, b) in a.iter().zip(&b) {
                    wide.extend(lanes.widening_mul(a, b, from.size(), from.is_signed())?);
                }
                wide
            }
            Op::Shift(left, a, count) => {
                self.each(*a, |lanes, value| lanes.shift(*left, value, *count, ty))?
            }
            Op::Negate(a) => self.each(*a, |lanes, value| lanes.negate(value, ty))?,
            Op::Extend(a) => {
                let from = type_of(*a);
                let values = self.node(*a)?;
                self.extend(values, from.size(), ty.size(), from.is_signed())?
            }
            Op::Truncate(a) => {
                let from = type_of(*a);
                let values = self.node(*a)?;
                self.truncate(values, from.size(), ty.size())?
            }
            Op::Convert(a) => {
                let from = type_of(*a);
                let values = self.node(*a)?;
                self.convert(values, from, ty)?
            }
        };
        self.values[node] = Some(values.clone());
        Some(values)
    }

    fn convert(&mut self, values: Vec<V>, from: CType, to: CType) -> Option<Vec<V>> {
        let mut lanes = self.select();
        match (from.size(), to.size()) {
            (4, 8) if to == CType::Double => {
                let mut wide = Vec::with_capacity(values.len() * 2);
                for value in &values {
                    wide.extend(lanes.widen_to_double(value, from)?);
                }
                Some(wide)
            }
            (8, 4) if from == CType::Double && values.len().is_multiple_of(2) => values
                .chunks(2)
                .map(|pair| lanes.narrow_from_double([&pair[0], &pair[1]], to))
                .collect(),
            (a, b) if a == b => values
                .iter()
                .map(|value| lanes.convert_same_size(value, from, to))
                .collect(),
            _ => None,
        }
    }
}

/// Code to run before the original loop, which stays in place after it.
fn vectorize(cx: &Context<'_>, shape: &Shape, header: &str, fresh: &mut Fresh) -> Option<Vec<I>> {
    let instrs = &cx.body[cx.range.clone()];
    let (steps, defined) = induction_steps(cx);
    // The scalar loop starts over from the variables alone.
    if defined
        .iter()
        .any(|name| cx.aliases.contains(name) || cx.globals.contains(name))
    {
        return None;
    }
    let mut eval = Evaluator {
        cx,
        pre: fresh,
        numbering: HashMap::new(),
        env: HashMap::new(),
        steps,
        defined,
        nodes: Vec::new(),
        reductions: Vec::new(),
        events: Vec::new(),
        streams: Vec::new(),
        no_wrap: Vec::new(),
        memory_invariants: HashSet::new(),
    };
    let mut test = None;
    for (at, instr) in instrs[..instrs.len()].iter().enumerate() {
        match instr {
            I::JumpIfZero(value, _) | I::JumpIfNotZero(value, _) if at == shape.test => {
                test = Some(eval.value(value)?);
            }
            I::Jump(_) => {}
            _ => eval.step(instr)?,
        }
    }
    if eval.events.is_empty() {
        return None;
    }

    // Every other variable must be local to one iteration.
    let inside = count_reads(instrs);
    for name in &eval.defined {
        if let Some(&step) = eval.steps.get(name) {
            match eval.env.get(name) {
                Some(Value::Linear(linear)) if linear.step == step => continue,
                _ => return None,
            }
        }
        if let Some(index) = eval.reductions.iter().position(|r| r.name == *name) {
            match eval.env.get(name) {
                Some(Value::Partial(i, version))
                    if *i == index
                        && *version > 0
                        && *version == eval.reductions[index].updates =>
                {
                    continue
                }
                _ => return None,
            }
        }
        if cx.uses.get(name) != inside.get(name) {
            return None;
        }
    }
    // Loads of lanes nobody uses need no vector form.
    let mut needed = vec![false; eval.nodes.len()];
    let mut stack: Vec<usize> = eval
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Store(_, node) | Event::Accumulate(_, _, node) => Some(*node),
            Event::Load(_) => None,
        })
        .collect();
    while let Some(node) = stack.pop() {
        if std::mem::replace(&mut needed[node], true) {
            continue;
        }
        match eval.nodes[node].op {
            Op::Load(_) | Op::Linear(_) => {}
            Op::Same(a)
            | Op::Shift(_, a, _)
            | Op::Extend(a)
            | Op::Truncate(a)
            | Op::Convert(a)
            | Op::Negate(a) => stack.push(a),
            Op::Binary(_, a, b) | Op::WideningMul(a, b) => stack.extend([a, b]),
        }
    }
    eval.events
        .retain(|event| !matches!(event, Event::Load(node) if !needed[*node]));
    let sizes = || {
        let nodes = eval.nodes.iter().zip(&needed);
        nodes
            .filter(|(_, needed)| **needed)
            .map(|(node, _)| node.ty.size())
    };
    let (smallest, largest) = (sizes().min()?, sizes().max()?);
    let mut lanes = 16 / smallest;
    if lanes * largest / 16 > MAX_REGISTERS_PER_VALUE {
        return None;
    }
    let work = needed.iter().filter(|needed| **needed).count();
    let reduces = !eval.reductions.is_empty();
    if smallest == largest && smallest >= 4 {
        lanes *= match work {
            0..=4 if reduces => 4,
            0..=8 => 2,
            _ => 1,
        };
    }

    let stores_to = |eval: &Evaluator<'_>| -> Vec<Option<String>> {
        eval.events
            .iter()
            .filter_map(|event| match event {
                Event::Store(stream, _) => Some(eval.object(&eval.streams[*stream].start, 0)),
                _ => None,
            })
            .collect()
    };
    let stored = stores_to(&eval);
    if eval.memory_invariants.iter().any(|name| {
        stored
            .iter()
            .any(|object| object.as_ref().is_none_or(|object| object == name))
    }) {
        return None;
    }

    // Pairs of accesses that one vector iteration would reorder.
    let accesses: Vec<(usize, bool)> = eval
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Load(node) => match eval.nodes[*node].op {
                Op::Load(stream) => Some((stream, false)),
                _ => None,
            },
            Event::Store(stream, _) => Some((*stream, true)),
            Event::Accumulate(..) => None,
        })
        .collect();
    let mut checks = Vec::new();
    for (at, &(second, writes)) in accesses.iter().enumerate() {
        for &(first, also_writes) in &accesses[..at] {
            let (x, y) = (&eval.streams[first], &eval.streams[second]);
            if !(writes || also_writes) || x.start == y.start && x.size == y.size {
                continue;
            }
            let objects = [&x.start, &y.start].map(|start| eval.object(start, 0));
            if let [Some(a), Some(b)] = &objects {
                if a != b {
                    continue;
                }
            }
            let check = (x.start.clone(), x.size, y.start.clone(), y.size);
            if !checks.contains(&check) {
                checks.push(check);
            }
        }
    }
    if checks.len() > MAX_RUNTIME_CHECKS {
        return None;
    }

    let Evaluator {
        nodes,
        reductions,
        events,
        streams,
        no_wrap,
        steps,
        ..
    } = eval;
    let pre = fresh;
    let count = trip_count(pre, cx, test?, shape, header)?;
    if let V::Constant(count) = count {
        while i64::from(lanes) > count && lanes > 16 / smallest {
            lanes /= 2;
        }
        if count < i64::from(lanes) {
            return None;
        }
    } else {
        let short = pre.binary(
            B::LessThan,
            count.clone(),
            V::Constant(i64::from(lanes)),
            CType::Int,
        );
        pre.emit(I::JumpIfNotZero(short, header.to_string()));
    }
    for linear in no_wrap {
        let span = if let V::Constant(count) = count {
            V::Constant(count.checked_mul(linear.step)?)
        } else {
            pre.binary(B::Mul, count.clone(), V::Constant(linear.step), CType::Long)
        };
        let start = pre.temp(CType::ULong);
        pre.emit(I::Copy {
            src: linear.start,
            dst: start.clone(),
        });
        let end = pre.binary(B::Add, start, span, CType::ULong);
        let top = pre.binary(B::ShiftRight, end, V::Constant(32), CType::ULong);
        pre.emit(I::JumpIfNotZero(top, header.to_string()));
    }
    for (x, x_size, y, y_size) in checks {
        let [x, y] = [x, y].map(|address| {
            let bits = pre.temp(CType::ULong);
            pre.emit(I::Copy {
                src: address,
                dst: bits.clone(),
            });
            bits
        });
        if x_size == y_size {
            // Safe unless the second access trails the first by less than
            // the bytes one vector iteration covers.
            let gap = pre.binary(B::Sub, y, x, CType::ULong);
            let gap = pre.binary(B::Sub, gap, V::Constant(1), CType::ULong);
            let limit = pre.temp(CType::ULong);
            pre.emit(I::Copy {
                src: V::Constant(i64::from(lanes * x_size - 1)),
                dst: limit.clone(),
            });
            let overlap = pre.binary(B::LessThan, gap, limit, CType::Int);
            pre.emit(I::JumpIfNotZero(overlap, header.to_string()));
            continue;
        }
        let mut before = Vec::new();
        for (a, size, b) in [(&x, x_size, &y), (&y, y_size, &x)] {
            let bytes = pre.binary(
                B::Mul,
                count.clone(),
                V::Constant(i64::from(size)),
                CType::Long,
            );
            let end = pre.binary(B::Add, a.clone(), bytes, CType::ULong);
            before.push(pre.binary(B::LessEqual, end, b.clone(), CType::Int));
        }
        let [a, b] = [before[0].clone(), before[1].clone()];
        let apart = pre.binary(B::BitwiseOr, a, b, CType::Int);
        pre.emit(I::JumpIfZero(apart, header.to_string()));
    }
    let whole = if let V::Constant(count) = count {
        V::Constant(count & -i64::from(lanes))
    } else {
        pre.binary(
            B::BitwiseAnd,
            count,
            V::Constant(-i64::from(lanes)),
            CType::Long,
        )
    };
    let left = pre.temp(CType::Long);
    pre.emit(I::Copy {
        src: whole.clone(),
        dst: left.clone(),
    });

    // One moving pointer for each distinct starting address.
    let mut pointers: Vec<(V, i32, V)> = Vec::new();
    let mut pointer_of = Vec::new();
    for stream in &streams {
        let known = pointers
            .iter()
            .find(|(start, size, _)| *start == stream.start && *size == stream.size);
        let pointer = match known {
            Some((_, _, pointer)) => pointer.clone(),
            None => {
                let pointer = pre.temp(CType::Pointer);
                pre.emit(I::Copy {
                    src: stream.start.clone(),
                    dst: pointer.clone(),
                });
                pointers.push((stream.start.clone(), stream.size, pointer.clone()));
                pointer
            }
        };
        pointer_of.push(pointer);
    }

    let counter = pre.counter;
    let mut emitter = Emitter {
        arch: cx.arch,
        lanes,
        values: nodes.iter().map(|_| None).collect(),
        nodes: &nodes,
        pre: Fresh {
            counter,
            types: Vec::new(),
            out: Vec::new(),
        },
        code: Fresh {
            counter,
            types: Vec::new(),
            out: Vec::new(),
        },
        latch: Vec::new(),
    };
    let mut totals = Vec::new();
    for reduction in &reductions {
        let ty = reduction.ty;
        let identity = match reduction.op.as_ref()? {
            B::Mul if ty.is_floating() => V::DoubleConstant(1.0),
            B::Mul => V::Constant(1),
            B::BitwiseAnd => V::Constant(-1),
            _ if ty.is_floating() => V::DoubleConstant(-0.0),
            _ => V::Constant(0),
        };
        let parts = emitter.registers(ty).min(4);
        let parts: Vec<V> = (0..parts)
            .map(|_| {
                emitter.ahead(|lanes| {
                    let start = lanes.splat(&identity, ty)?;
                    let part = lanes.sink.temp(CType::Vector128);
                    lanes.sink.emit(I::Copy {
                        src: start,
                        dst: part.clone(),
                    });
                    Some(part)
                })
            })
            .collect::<Option<_>>()?;
        totals.push(parts);
    }
    for event in &events {
        match event {
            Event::Load(node) => {
                let Op::Load(stream) = nodes[*node].op else {
                    return None;
                };
                let values = (0..emitter.registers(nodes[*node].ty))
                    .map(|register| {
                        let address = displaced(&mut emitter.code, &pointer_of[stream], register);
                        let dst = emitter.code.temp(CType::Vector128);
                        emitter.code.emit(I::Load {
                            volatile: false,
                            src_ptr: address,
                            dst: dst.clone(),
                        });
                        dst
                    })
                    .collect();
                emitter.values[*node] = Some(values);
            }
            Event::Store(stream, node) => {
                for (register, value) in emitter.node(*node)?.into_iter().enumerate() {
                    let address = displaced(&mut emitter.code, &pointer_of[*stream], register);
                    emitter.code.emit(I::Store {
                        volatile: false,
                        src: value,
                        dst_ptr: address,
                    });
                }
            }
            Event::Accumulate(index, op, node) => {
                let ty = reductions[*index].ty;
                let parts = &totals[*index];
                for (register, value) in emitter.node(*node)?.iter().enumerate() {
                    let part = &parts[register % parts.len()];
                    let next = emitter.select().binary(op, part, value, ty)?;
                    emitter.code.emit(I::Copy {
                        src: next,
                        dst: part.clone(),
                    });
                }
            }
        }
    }
    for (value, advance, ty) in std::mem::take(&mut emitter.latch) {
        let next = emitter.select().binary(&B::Add, &value, &advance, ty)?;
        emitter.code.emit(I::Copy {
            src: next,
            dst: value,
        });
    }
    let code = &mut emitter.code;
    for (_, size, pointer) in &pointers {
        let next = code.temp(CType::Pointer);
        code.emit(I::AddPtr {
            ptr: pointer.clone(),
            index: V::Constant(i64::from(lanes * size)),
            scale: 1,
            dst: next.clone(),
        });
        code.emit(I::Copy {
            src: next,
            dst: pointer.clone(),
        });
    }
    let next = code.binary(
        B::Sub,
        left.clone(),
        V::Constant(i64::from(lanes)),
        CType::Long,
    );
    code.emit(I::Copy {
        src: next,
        dst: left.clone(),
    });
    let again = format!("{header}.vector");
    code.emit(I::JumpIfNotZero(left, again.clone()));

    // Bring the scalar state up to date.
    for (reduction, parts) in reductions.iter().zip(&totals) {
        let op = reduction.op.as_ref()?;
        let ty = reduction.ty;
        let mut lanes = Lanes {
            arch: cx.arch,
            sink: &mut *code,
        };
        let mut all = parts[0].clone();
        for part in &parts[1..] {
            all = lanes.binary(op, &all, part, ty)?;
        }
        let total = lanes.reduce(op, &all, ty)?;
        let next = code.binary(op.clone(), V::Var(reduction.name.clone()), total, ty);
        code.emit(I::Copy {
            src: next,
            dst: V::Var(reduction.name.clone()),
        });
    }
    let mut advanced: Vec<_> = steps.into_iter().collect();
    advanced.sort();
    for (name, step) in advanced {
        let ty = cx.type_of(&name);
        let by = if let V::Constant(whole) = whole {
            V::Constant(whole.checked_mul(step)?)
        } else if step == 1 {
            whole.clone()
        } else {
            code.binary(B::Mul, whole.clone(), V::Constant(step), CType::Long)
        };
        let by = if ty.size() < 8 && matches!(by, V::Var(_)) {
            let narrow = code.temp(ty);
            code.emit(I::Truncate {
                src: by,
                dst: narrow.clone(),
            });
            narrow
        } else {
            by
        };
        let next = code.binary(B::Add, V::Var(name.clone()), by, ty);
        code.emit(I::Copy {
            src: next,
            dst: V::Var(name),
        });
    }

    let Emitter {
        pre: ahead, code, ..
    } = emitter;
    pre.counter = code.counter;
    pre.types.extend(ahead.types);
    pre.types.extend(code.types);
    let mut prefix = std::mem::take(&mut pre.out);
    prefix.extend(ahead.out);
    prefix.push(I::Label(again));
    prefix.extend(code.out);
    remove_unused(&mut prefix);
    Some(prefix)
}

fn displaced(code: &mut Fresh, pointer: &V, register: usize) -> V {
    if register == 0 {
        return pointer.clone();
    }
    let dst = code.temp(CType::Pointer);
    code.emit(I::AddPtr {
        ptr: pointer.clone(),
        index: V::Constant(16 * register as i64),
        scale: 1,
        dst: dst.clone(),
    });
    dst
}

/// Drop pure instructions whose new temporaries turned out not to be needed.
fn remove_unused(code: &mut Vec<I>) {
    loop {
        let reads = count_reads(code);
        let before = code.len();
        code.retain(|instr| {
            defined_name(instr).is_none_or(|name| {
                !name.starts_with("__rnqcc_tmp.vector.") || reads.contains_key(&name)
            })
        });
        if code.len() == before {
            return;
        }
    }
}
