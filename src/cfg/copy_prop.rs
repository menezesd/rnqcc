//! Global copy propagation over reaching `dst = src` copies.
//!
//! Each distinct copy gets a dense id, so the set reaching a program point is a
//! bitset and the meet over predecessors is a word-wide intersection.

use super::{get_instr_dst, BasicBlock, Cfg, NodeId, VarInterner, Worklist};
use crate::bitset::BitSet;
use crate::types::{CType, TackyBinaryOp, TackyInstr, TackyVal};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

const TEMP_PREFIX: &str = "__rnqcc_tmp.";

/// The value a copy assigns: an interned variable or a constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CopySrc {
    Var(u32),
    Constant(i64),
    Int128Constant(i128),
    UInt128Constant(u128),
    DoubleConstant(u64), // store as bits for Eq/Hash
}

impl CopySrc {
    fn can_replace_typed(self, ty: CType) -> bool {
        match self {
            Self::Var(_) => true,
            Self::Constant(_) => false,
            Self::Int128Constant(_) => ty == CType::Int128,
            Self::UInt128Constant(_) => ty == CType::UInt128,
            Self::DoubleConstant(_) => can_propagate_double_constant_to(ty),
        }
    }
}

fn can_propagate_double_constant_to(ty: CType) -> bool {
    matches!(ty, CType::Double)
}

/// How one instruction changes the set of reaching copies.
#[derive(Clone, Copy)]
enum Transfer {
    Keep,
    /// Everything may have been overwritten.
    Clear,
    /// The variable was redefined by something other than a tracked copy.
    Kill(u32),
    /// Any address-taken variable, and optionally a result, was overwritten.
    KillAliased(Option<u32>),
    /// A new copy, unless it or its mirror image already reaches.
    Gen {
        copy: u32,
        mirror: Option<u32>,
    },
}

/// Every copy seen in the function, with the indexes needed to kill and look
/// them up by variable.
struct CopyTable<'a> {
    vars: VarInterner,
    ids: HashMap<(CopySrc, u32), u32>,
    copies: Vec<(CopySrc, u32)>,
    /// By variable: copies that read or define it.
    touching: Vec<Vec<u32>>,
    /// By variable: copies that define it.
    defining: Vec<Vec<u32>>,
    aliased_vars: &'a HashSet<String>,
    /// Copies that read or define an address-taken variable.
    aliased: BitSet,
    types: &'a IndexMap<String, CType>,
}

impl<'a> CopyTable<'a> {
    fn new(aliased_vars: &'a HashSet<String>, types: &'a IndexMap<String, CType>) -> Self {
        Self {
            vars: VarInterner::default(),
            ids: HashMap::new(),
            copies: Vec::new(),
            touching: Vec::new(),
            defining: Vec::new(),
            aliased_vars,
            aliased: BitSet::default(),
            types,
        }
    }

    fn intern_var(&mut self, name: &str) -> u32 {
        let id = self.vars.intern(name);
        if self.touching.len() < self.vars.len() {
            self.touching.resize(self.vars.len(), Vec::new());
            self.defining.resize(self.vars.len(), Vec::new());
        }
        id
    }

    fn intern_copy(&mut self, src: CopySrc, dst: u32) -> u32 {
        if let Some(&id) = self.ids.get(&(src, dst)) {
            return id;
        }
        let id = self.copies.len() as u32;
        self.ids.insert((src, dst), id);
        self.copies.push((src, dst));
        self.defining[dst as usize].push(id);
        self.touching[dst as usize].push(id);
        let mut aliased = self.is_aliased(dst);
        if let CopySrc::Var(src) = src {
            aliased |= self.is_aliased(src);
            if src != dst {
                self.touching[src as usize].push(id);
            }
        }
        if aliased {
            self.aliased.insert(id);
        }
        id
    }

    fn is_aliased(&self, var: u32) -> bool {
        self.aliased_vars.contains(self.vars.name(var))
    }

    /// The copy with source and destination swapped, if it was ever interned.
    fn mirror(&self, copy: u32) -> Option<u32> {
        match self.copies[copy as usize] {
            (CopySrc::Var(src), dst) => self.ids.get(&(CopySrc::Var(dst), src)).copied(),
            _ => None,
        }
    }

    fn gen(&mut self, src: CopySrc, dst: u32) -> Transfer {
        let copy = self.intern_copy(src, dst);
        Transfer::Gen {
            copy,
            mirror: self.mirror(copy),
        }
    }

    fn type_of(&self, name: &str) -> CType {
        self.types.get(name).copied().unwrap_or(CType::Int)
    }

    fn lower(&mut self, instr: &TackyInstr) -> Transfer {
        match instr {
            TackyInstr::Copy {
                src,
                dst: TackyVal::Var(dst_name),
            } => {
                let dst = self.intern_var(dst_name);
                let src = match src {
                    TackyVal::Var(src_name) => {
                        let st = self.type_of(src_name);
                        let dt = self.type_of(dst_name);
                        // A typed use can depend on the conversion even
                        // when the two operands have the same width.
                        let same_type = st == dt
                            || (st.is_char() && dt.is_char() && st.is_signed() == dt.is_signed());
                        same_type.then(|| CopySrc::Var(self.intern_var(src_name)))
                    }
                    TackyVal::Constant(c) => Some(CopySrc::Constant(*c)),
                    TackyVal::Int128Constant(c) => (self.types.get(dst_name)
                        == Some(&CType::Int128))
                    .then_some(CopySrc::Int128Constant(*c)),
                    TackyVal::UInt128Constant(c) => (self.types.get(dst_name)
                        == Some(&CType::UInt128))
                    .then_some(CopySrc::UInt128Constant(*c)),
                    TackyVal::DoubleConstant(c) => {
                        can_propagate_double_constant_to(self.type_of(dst_name))
                            .then_some(CopySrc::DoubleConstant(c.to_bits()))
                    }
                };
                match src {
                    Some(src) => self.gen(src, dst),
                    None => Transfer::Kill(dst),
                }
            }
            TackyInstr::CopyStruct { src_name, dst_name } => {
                let src = self.intern_var(src_name);
                let dst = self.intern_var(dst_name);
                self.gen(CopySrc::Var(src), dst)
            }
            TackyInstr::FunCall { .. }
            | TackyInstr::AtomicFetch { .. }
            | TackyInstr::AtomicExchange { .. }
            | TackyInstr::AtomicCompareExchange { .. }
            | TackyInstr::AtomicCompareSwap { .. } => {
                Transfer::KillAliased(get_instr_dst(instr).map(|dst| self.intern_var(dst)))
            }
            // A pointer parameter may alias any addressable local or another
            // parameter even when no GetAddress appears in this function.
            // Without clearing all copies, propagation can reuse a value that
            // the store has just overwritten through an unknown pointer.
            TackyInstr::Store { .. }
            | TackyInstr::BuiltinSetjmp { .. }
            | TackyInstr::BuiltinLongjmp { .. }
            | TackyInstr::VaStart { .. }
            | TackyInstr::InlineAsm(_) => Transfer::Clear,
            _ => match get_instr_dst(instr) {
                Some(dst) => Transfer::Kill(self.intern_var(dst)),
                None => Transfer::Keep,
            },
        }
    }

    fn kill(&self, var: u32, current: &mut BitSet) {
        for &copy in &self.touching[var as usize] {
            current.remove(copy);
        }
    }

    fn apply(&self, transfer: Transfer, current: &mut BitSet) {
        match transfer {
            Transfer::Keep => {}
            Transfer::Clear => current.clear(),
            Transfer::Kill(var) => self.kill(var, current),
            Transfer::KillAliased(dst) => {
                current.subtract(&self.aliased);
                if let Some(dst) = dst {
                    self.kill(dst, current);
                }
            }
            Transfer::Gen { copy, mirror } => {
                if current.contains(copy) || mirror.is_some_and(|m| current.contains(m)) {
                    return;
                }
                self.kill(self.copies[copy as usize].1, current);
                current.insert(copy);
            }
        }
    }
}

/// The copies available at one program point.
struct Reaching<'a> {
    table: &'a CopyTable<'a>,
    copies: &'a BitSet,
}

impl Reaching<'_> {
    /// The value most recently copied into `var`. Generating a copy kills all
    /// others with the same destination, so at most one can reach.
    fn value_of(&self, var: u32) -> Option<CopySrc> {
        self.table.defining[var as usize]
            .iter()
            .find(|&&copy| self.copies.contains(copy))
            .map(|&copy| self.table.copies[copy as usize].0)
    }

    /// Follows the chain of copies feeding `name` as far as `can_use` allows.
    fn resolve(&self, name: &str, can_use: impl Fn(CopySrc) -> bool) -> Option<TackyVal> {
        let mut var = self.table.vars.get(name)?;
        let mut seen = Vec::new();
        let mut resolved = None;
        while !seen.contains(&var) {
            seen.push(var);
            match self.value_of(var).filter(|&src| can_use(src)) {
                Some(CopySrc::Var(src)) => {
                    resolved = Some(src);
                    var = src;
                }
                Some(CopySrc::Constant(c)) => return Some(TackyVal::Constant(c)),
                Some(CopySrc::Int128Constant(c)) => return Some(TackyVal::Int128Constant(c)),
                Some(CopySrc::UInt128Constant(c)) => return Some(TackyVal::UInt128Constant(c)),
                Some(CopySrc::DoubleConstant(bits)) => {
                    return Some(TackyVal::DoubleConstant(f64::from_bits(bits)))
                }
                None => break,
            }
        }
        resolved.map(|var| TackyVal::Var(self.table.vars.name(var).to_string()))
    }

    fn has_copy(&self, src: CopySrc, dst: u32) -> bool {
        self.table
            .ids
            .get(&(src, dst))
            .is_some_and(|&copy| self.copies.contains(copy))
    }

    /// Whether two variables are already known to hold the same value.
    fn already_equal(&self, a: &str, b: &str) -> bool {
        let (Some(a), Some(b)) = (self.table.vars.get(a), self.table.vars.get(b)) else {
            return false;
        };
        self.has_copy(CopySrc::Var(a), b) || self.has_copy(CopySrc::Var(b), a)
    }
}

pub fn copy_propagation(
    cfg: &mut Cfg,
    aliased_vars: &HashSet<String>,
    types: &IndexMap<String, CType>,
) {
    let mut table = CopyTable::new(aliased_vars, types);
    let readers = TempReaders::new(cfg, &mut table);
    // Give copies that can outlive their block the lowest ids. The sets kept
    // per block then stay small however many block-local temporaries exist.
    for block in &cfg.blocks {
        for instr in &block.instructions {
            if let Some(dst) = copy_dst(instr) {
                if !readers.dead_after(dst, block.id, &table) {
                    table.lower(instr);
                }
            }
        }
    }
    let mut transfers: Vec<Vec<Transfer>> = cfg
        .blocks
        .iter()
        .map(|block| {
            let instrs = block.instructions.iter();
            instrs.map(|instr| table.lower(instr)).collect()
        })
        .collect();
    // A mirror copy may have been interned after the copy it mirrors.
    for transfer in transfers.iter_mut().flatten() {
        if let Transfer::Gen { copy, mirror } = transfer {
            *mirror = table.mirror(*copy);
        }
    }

    // Initialize block facts conservatively. Growing from empty may miss some
    // available copies in exotic unreachable cycles, but never invents copies.
    let block_count = cfg.blocks.len();
    let mut block_out = vec![BitSet::default(); block_count];
    let dead_temps = readers.dead_copies(&table, block_count);
    let mut current = BitSet::default();
    let mut worklist = Worklist::new(0..block_count);

    while let Some(id) = worklist.pop() {
        meet_copies(&cfg.blocks[id], &block_out, &mut current);
        for &transfer in &transfers[id] {
            table.apply(transfer, &mut current);
        }
        current.subtract(&dead_temps.everywhere);
        for &copy in &dead_temps.after_block[id] {
            current.remove(copy);
        }
        if block_out[id] != current {
            block_out[id].copy_from(&current);
            for successor in &cfg.blocks[id].successors {
                worklist.push(successor);
            }
        }
    }

    // Rewrite instructions using reaching copies
    for block in &mut cfg.blocks {
        meet_copies(block, &block_out, &mut current);
        let old = std::mem::take(&mut block.instructions);
        block.instructions.reserve(old.len());
        for instr in &old {
            let reaching = Reaching {
                table: &table,
                copies: &current,
            };
            if let Some(rewritten) = rewrite_instruction(instr, &reaching, types) {
                // Substitution can create copies the analysis never saw.
                let transfer = table.lower(&rewritten);
                table.apply(transfer, &mut current);
                block.instructions.push(rewritten);
            }
        }
    }
}

/// Intersects the copies leaving every predecessor of `block` into `out`.
fn meet_copies(block: &BasicBlock, block_out: &[BitSet], out: &mut BitSet) {
    out.clear();
    if block.predecessors.contains(&NodeId::Entry) {
        return; // No copies reach from entry
    }
    let mut predecessors = block.predecessors.iter().filter_map(|pred| match pred {
        NodeId::Block(id) => Some(&block_out[*id]),
        _ => None,
    });
    if let Some(first) = predecessors.next() {
        out.copy_from(first);
        for pred_out in predecessors {
            out.intersect_with(pred_out);
        }
    }
}

fn copy_dst(instr: &TackyInstr) -> Option<&str> {
    match instr {
        TackyInstr::Copy {
            dst: TackyVal::Var(dst),
            ..
        } => Some(dst),
        TackyInstr::CopyStruct { dst_name, .. } => Some(dst_name),
        _ => None,
    }
}

/// Where compiler temporaries are read: by variable, the only block reading it,
/// or None if there are several.
///
/// Temporaries referenced in only one block need no reaching-copy facts after
/// that block. Keeping them makes long switch statements carry an ever-growing
/// set of dead facts through every case comparison.
struct TempReaders(HashMap<u32, Option<usize>>);

/// Copies into temporaries that need no fact past some point.
struct DeadTempCopies {
    /// Copies into temporaries that are never read.
    everywhere: BitSet,
    /// By block: copies into temporaries read only in that block.
    after_block: Vec<Vec<u32>>,
}

impl TempReaders {
    fn new(cfg: &Cfg, table: &mut CopyTable) -> Self {
        let mut readers: HashMap<u32, Option<usize>> = HashMap::new();
        for block in &cfg.blocks {
            for instr in &block.instructions {
                crate::optimize::for_each_instr_source_var(instr, |name| {
                    if name.starts_with(TEMP_PREFIX) {
                        readers
                            .entry(table.intern_var(name))
                            .and_modify(|reader| {
                                if *reader != Some(block.id) {
                                    *reader = None;
                                }
                            })
                            .or_insert(Some(block.id));
                    }
                });
            }
        }
        Self(readers)
    }

    /// Whether no block after `block` can use a copy into `dst`.
    fn dead_after(&self, dst: &str, block: usize, table: &CopyTable) -> bool {
        if !dst.starts_with(TEMP_PREFIX) || table.aliased_vars.contains(dst) {
            return false;
        }
        match table.vars.get(dst).and_then(|dst| self.0.get(&dst)) {
            None => true,
            Some(reader) => *reader == Some(block),
        }
    }

    fn dead_copies(&self, table: &CopyTable, block_count: usize) -> DeadTempCopies {
        let mut dead = DeadTempCopies {
            everywhere: BitSet::default(),
            after_block: vec![Vec::new(); block_count],
        };
        for (copy, &(_, dst)) in table.copies.iter().enumerate() {
            if !table.vars.name(dst).starts_with(TEMP_PREFIX) || table.is_aliased(dst) {
                continue;
            }
            match self.0.get(&dst) {
                None => {
                    dead.everywhere.insert(copy as u32);
                }
                Some(Some(block)) => dead.after_block[*block].push(copy as u32),
                Some(None) => {}
            }
        }
        dead
    }
}

fn replace_operand(val: &TackyVal, reaching: &Reaching) -> TackyVal {
    if let TackyVal::Var(name) = val {
        if let Some(replacement) = reaching.resolve(name, |_| true) {
            return replacement;
        }
    }
    val.clone()
}

/// Like [`replace_operand`], but only uses constants that preserve the type.
fn replace_operand_typed(
    val: &TackyVal,
    reaching: &Reaching,
    types: &IndexMap<String, CType>,
) -> TackyVal {
    if let TackyVal::Var(name) = val {
        let ty = types.get(name).copied().unwrap_or(CType::Int);
        if let Some(replacement) = reaching.resolve(name, |src| src.can_replace_typed(ty)) {
            return replacement;
        }
    }
    val.clone()
}

fn replace_named_source(name: &str, reaching: &Reaching) -> String {
    match reaching.resolve(name, |src| matches!(src, CopySrc::Var(_))) {
        Some(TackyVal::Var(src)) => src,
        _ => name.to_string(),
    }
}

fn is_redundant_copy(src: &TackyVal, dst: &TackyVal, reaching: &Reaching) -> bool {
    let TackyVal::Var(dst_name) = dst else {
        return false;
    };
    let src = match src {
        TackyVal::Var(src_name) => {
            return src_name == dst_name || reaching.already_equal(src_name, dst_name)
        }
        TackyVal::Constant(c) => CopySrc::Constant(*c),
        TackyVal::Int128Constant(c) => CopySrc::Int128Constant(*c),
        TackyVal::UInt128Constant(c) => CopySrc::UInt128Constant(*c),
        TackyVal::DoubleConstant(c) => CopySrc::DoubleConstant(c.to_bits()),
    };
    let dst = reaching.table.vars.get(dst_name);
    dst.is_some_and(|dst| reaching.has_copy(src, dst))
}

fn rewrite_instruction(
    instr: &TackyInstr,
    reaching: &Reaching,
    types: &IndexMap<String, CType>,
) -> Option<TackyInstr> {
    match instr {
        TackyInstr::Copy { src, dst } => {
            // A copy into a long double converts, and how depends on the
            // signedness of the source, which an integer constant lacks.
            let converts = matches!(dst, TackyVal::Var(name)
                if types.get(name) == Some(&CType::LongDouble));
            let new_src = if converts {
                replace_operand_typed(src, reaching, types)
            } else {
                replace_operand(src, reaching)
            };
            if is_redundant_copy(&new_src, dst, reaching) {
                return None;
            }
            Some(TackyInstr::Copy {
                src: new_src,
                dst: dst.clone(),
            })
        }
        TackyInstr::Return(val) => Some(TackyInstr::Return(replace_operand(val, reaching))),
        TackyInstr::Unary { op, src, dst } => Some(TackyInstr::Unary {
            op: op.clone(),
            src: replace_operand(src, reaching),
            dst: dst.clone(),
        }),
        TackyInstr::Binary {
            op,
            left,
            right,
            dst,
        } => {
            // Comparisons and right shifts depend on operand signedness.  Keep
            // typed temporaries when replacing them with an untyped constant
            // would make codegen choose a different width or signed shift.
            let is_cmp = matches!(
                op,
                TackyBinaryOp::Equal
                    | TackyBinaryOp::NotEqual
                    | TackyBinaryOp::LessThan
                    | TackyBinaryOp::LessEqual
                    | TackyBinaryOp::GreaterThan
                    | TackyBinaryOp::GreaterEqual
            );
            let needs_typed_replacement = is_cmp || matches!(op, TackyBinaryOp::ShiftRight);
            let new_left = if needs_typed_replacement {
                replace_operand_typed(left, reaching, types)
            } else {
                replace_operand(left, reaching)
            };
            let new_right = if needs_typed_replacement {
                replace_operand_typed(right, reaching, types)
            } else {
                replace_operand(right, reaching)
            };
            Some(TackyInstr::Binary {
                op: op.clone(),
                left: new_left,
                right: new_right,
                dst: dst.clone(),
            })
        }
        TackyInstr::JumpIfZero(val, target) => Some(TackyInstr::JumpIfZero(
            replace_operand(val, reaching),
            target.clone(),
        )),
        TackyInstr::JumpIfNotZero(val, target) => Some(TackyInstr::JumpIfNotZero(
            replace_operand(val, reaching),
            target.clone(),
        )),
        TackyInstr::JumpIndirect(val) => {
            Some(TackyInstr::JumpIndirect(replace_operand(val, reaching)))
        }
        TackyInstr::BuiltinSetjmp {
            buf,
            dst,
            label,
            end_label,
        } => Some(TackyInstr::BuiltinSetjmp {
            buf: replace_operand(buf, reaching),
            dst: dst.clone(),
            label: label.clone(),
            end_label: end_label.clone(),
        }),
        TackyInstr::BuiltinLongjmp { buf, value } => Some(TackyInstr::BuiltinLongjmp {
            buf: replace_operand(buf, reaching),
            value: replace_operand_typed(value, reaching, types),
        }),
        TackyInstr::Truncate { src, dst } => Some(TackyInstr::Truncate {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::SignExtend { src, dst } => Some(TackyInstr::SignExtend {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::ZeroExtend { src, dst } => Some(TackyInstr::ZeroExtend {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::Store {
            volatile,
            src,
            dst_ptr,
        } => {
            // Replace Store src, but only with constants if the type is preserved
            let new_src = replace_operand_typed(src, reaching, types);
            Some(TackyInstr::Store {
                volatile: *volatile,
                src: new_src,
                dst_ptr: replace_operand(dst_ptr, reaching),
            })
        }
        TackyInstr::Load {
            volatile,
            src_ptr,
            dst,
        } => Some(TackyInstr::Load {
            volatile: *volatile,
            src_ptr: replace_operand(src_ptr, reaching),
            dst: dst.clone(),
        }),
        TackyInstr::AtomicFetch {
            op,
            ptr,
            arg,
            return_old,
            dst,
        } => Some(TackyInstr::AtomicFetch {
            op: op.clone(),
            ptr: replace_operand(ptr, reaching),
            arg: replace_operand_typed(arg, reaching, types),
            return_old: *return_old,
            dst: dst.clone(),
        }),
        TackyInstr::AtomicExchange { ptr, value, dst } => Some(TackyInstr::AtomicExchange {
            ptr: replace_operand(ptr, reaching),
            value: replace_operand_typed(value, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::AtomicCompareExchange {
            ptr,
            expected,
            desired,
            dst,
        } => Some(TackyInstr::AtomicCompareExchange {
            ptr: replace_operand(ptr, reaching),
            expected: replace_operand_typed(expected, reaching, types),
            desired: replace_operand_typed(desired, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::AtomicCompareSwap {
            ptr,
            expected,
            desired,
            return_old,
            dst,
        } => Some(TackyInstr::AtomicCompareSwap {
            ptr: replace_operand(ptr, reaching),
            expected: replace_operand_typed(expected, reaching, types),
            desired: replace_operand_typed(desired, reaching, types),
            return_old: *return_old,
            dst: dst.clone(),
        }),
        TackyInstr::DoubleToInt { src, dst } => Some(TackyInstr::DoubleToInt {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::FloatToInt { src, dst } => Some(TackyInstr::FloatToInt {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::DoubleToUInt { src, dst } => Some(TackyInstr::DoubleToUInt {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::FloatToUInt { src, dst } => Some(TackyInstr::FloatToUInt {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::IntToDouble { src, dst } => Some(TackyInstr::IntToDouble {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::IntToFloat { src, dst } => Some(TackyInstr::IntToFloat {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::UIntToDouble { src, dst } => Some(TackyInstr::UIntToDouble {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::UIntToFloat { src, dst } => Some(TackyInstr::UIntToFloat {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::FloatToDouble { src, dst } => Some(TackyInstr::FloatToDouble {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::DoubleToFloat { src, dst } => Some(TackyInstr::DoubleToFloat {
            src: replace_operand_typed(src, reaching, types),
            dst: dst.clone(),
        }),
        TackyInstr::Vector(vector) => {
            let mut vector = vector.clone();
            // Integer constants need a scratch register each, of which there
            // are two. Floating ones have to be in a register already.
            let mut constants = 0;
            for arg in &mut vector.args {
                let new = replace_operand_typed(arg, reaching, types);
                match new {
                    TackyVal::Constant(_) if constants == 2 => continue,
                    TackyVal::Constant(_) => constants += 1,
                    TackyVal::Var(_) => {}
                    _ => continue,
                }
                *arg = new;
            }
            Some(TackyInstr::Vector(vector))
        }
        // Don't rewrite GetAddress (uses address, not value; changing address breaks aliasing)
        TackyInstr::GetAddress { .. } => Some(instr.clone()),
        TackyInstr::FunCall {
            name,
            args,
            dst,
            stack_arg_indices,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups,
            aligned_arg_groups,
            variadic,
            fixed_flat_arg_count,
            hidden_return,
            indirect,
        } => {
            let new_args: Vec<TackyVal> = args
                .iter()
                .map(|a| replace_operand_typed(a, reaching, types))
                .collect();
            let new_name = if *indirect {
                replace_named_source(name, reaching)
            } else {
                name.clone()
            };
            Some(TackyInstr::FunCall {
                name: new_name,
                args: new_args,
                dst: dst.clone(),
                stack_arg_indices: stack_arg_indices.clone(),
                memory_arg_blocks: memory_arg_blocks.clone(),
                struct_arg_groups: struct_arg_groups.clone(),
                hfa_arg_groups: hfa_arg_groups.clone(),
                aligned_arg_groups: aligned_arg_groups.clone(),
                variadic: *variadic,
                fixed_flat_arg_count: *fixed_flat_arg_count,
                hidden_return: *hidden_return,
                indirect: *indirect,
            })
        }
        TackyInstr::AddPtr {
            ptr,
            index,
            scale,
            dst,
        } => Some(TackyInstr::AddPtr {
            ptr: replace_operand(ptr, reaching),
            index: replace_operand(index, reaching),
            scale: *scale,
            dst: dst.clone(),
        }),
        TackyInstr::CopyToOffset {
            src,
            dst_name,
            offset,
        } => {
            // Use typed replacement to avoid losing type info for small constants
            Some(TackyInstr::CopyToOffset {
                src: replace_operand_typed(src, reaching, types),
                dst_name: dst_name.clone(),
                offset: *offset,
            })
        }
        TackyInstr::CopyFromOffset {
            src_name,
            offset,
            dst,
        } => Some(TackyInstr::CopyFromOffset {
            src_name: replace_named_source(src_name, reaching),
            offset: *offset,
            dst: dst.clone(),
        }),
        TackyInstr::CopyStruct { src_name, dst_name } => {
            if reaching.already_equal(src_name, dst_name) {
                return None; // Eliminate redundant struct copy
            }
            Some(TackyInstr::CopyStruct {
                src_name: replace_named_source(src_name, reaching),
                dst_name: dst_name.clone(),
            })
        }
        _ => Some(instr.clone()),
    }
}
