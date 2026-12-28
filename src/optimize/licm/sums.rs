//! Shorten the loop-carried dependency in `acc + a + b + c + ...`.
//! All operands must already be available. Never move a load or cross a
//! statement, a label, or any instruction other than an unsigned addition.
use super::*;
use TackyVal::Var;

fn add(instr: &TackyInstr) -> Option<(&str, &str, &str)> {
    match instr {
        TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: Var(a),
            right: Var(b),
            dst: Var(dst),
        } => Some((a, b, dst)),
        _ => None,
    }
}

pub(super) fn balance(cfg: &mut Cfg, visits: &[usize], licm: &Licm<'_>) -> bool {
    // Require at least four independent terms to pay for the extra live
    // partials. Avoid building use counts in functions without such a run.
    const MIN: usize = 4;
    let candidate = |b: &crate::cfg::BasicBlock| {
        visits[b.id] != 0
            && b.instructions
                .windows(MIN)
                .any(|w| w.iter().all(|i| add(i).is_some()))
    };
    if !cfg.blocks.iter().any(candidate) {
        return false;
    }
    let mut uses = HashMap::new();
    for instr in cfg.blocks.iter().flat_map(|b| &b.instructions) {
        for_each_instr_source_var(instr, |n| {
            if is_licm_temporary(n) {
                *uses.entry(n.to_owned()).or_insert(0usize) += 1;
            }
        });
    }

    let mut changed = false;
    for block in cfg.blocks.iter_mut().filter(|b| candidate(b)) {
        // A local first read here and written later in this block can be
        // waiting on the preceding trip. Leave that addition until last.
        let mut first_write = HashMap::new();
        for (i, instr) in block.instructions.iter().enumerate() {
            for_each_instr_defined_var(instr, |n| {
                first_write.entry(n.to_owned()).or_insert(i);
            });
        }
        let body = &mut block.instructions;
        let mut start = 0;
        while start + MIN <= body.len() {
            let Some((a, b, _)) = add(&body[start]) else {
                start += 1;
                continue;
            };
            let carried = |n: &str| first_write.get(n).is_some_and(|&i| i > start);
            let (acc, first) = if carried(a) { (a, b) } else { (b, a) };
            let ty = licm.types.get(acc);
            let local = |n: &str| licm.types.get(n) == ty && !licm.may_change_unseen(n);
            if !carried(acc)
                || !matches!(ty, Some(CType::UInt | CType::ULong))
                || !local(acc)
                || !local(first)
                || first == acc
            {
                start += 1;
                continue;
            }

            let mut terms = vec![Var(first.to_owned())];
            let mut prev = None;
            for instr in &body[start..] {
                let Some((left, right, dst)) = add(instr) else {
                    break;
                };
                if !is_licm_temporary(dst)
                    || !local(dst)
                    || !licm
                        .def_sites
                        .get(dst)
                        .is_some_and(|sites| sites.len() == 1)
                {
                    break;
                }
                if let Some(sum) = prev {
                    if left != sum || uses.get(sum) != Some(&1) || right == acc || !local(right) {
                        break;
                    }
                    terms.push(Var(right.to_owned()));
                }
                prev = Some(dst);
            }
            let len = terms.len();
            if len >= MIN {
                let acc = Var(acc.to_owned());
                let (partials, last) = body[start..start + len].split_at_mut(len - 1);
                let sum = tree(partials, &terms);
                set_operands(&mut last[0], acc, sum);
                changed = true;
            }
            start += len;
        }
    }
    changed
}

// Reuse the existing temporaries in postorder so the final name and every
// instruction outside the chain stay untouched.
fn tree(body: &mut [TackyInstr], terms: &[TackyVal]) -> TackyVal {
    let Some((root, rest)) = body.split_last_mut() else {
        return terms[0].clone();
    };
    let mid = terms.len() / 2;
    let (left, right) = rest.split_at_mut(mid - 1);
    set_operands(root, tree(left, &terms[..mid]), tree(right, &terms[mid..]))
}

fn set_operands(instr: &mut TackyInstr, a: TackyVal, b: TackyVal) -> TackyVal {
    let TackyInstr::Binary {
        left, right, dst, ..
    } = instr
    else {
        unreachable!()
    };
    *left = a;
    *right = b;
    dst.clone()
}
