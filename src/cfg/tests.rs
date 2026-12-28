use super::*;
use indexmap::IndexMap;

fn v(name: &str) -> TackyVal {
    TackyVal::Var(name.to_string())
}

fn typed_vars(vars: &[(&str, CType)]) -> IndexMap<String, CType> {
    vars.iter()
        .map(|(name, ty)| ((*name).to_string(), *ty))
        .collect()
}

#[test]
fn cfg_treats_nonlocal_jump_as_terminator() {
    let cfg = Cfg::build(vec![
        TackyInstr::NonlocalJump("outer_label".to_string()),
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    assert_eq!(cfg.blocks.len(), 2);
    assert_eq!(cfg.blocks[0].successors, vec![NodeId::Exit]);
    assert!(cfg.blocks[1].predecessors.is_empty());
}

#[test]
fn cfg_treats_builtin_longjmp_as_terminator() {
    let cfg = Cfg::build(vec![
        TackyInstr::BuiltinLongjmp {
            buf: v("env"),
            value: TackyVal::Constant(1),
        },
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    assert_eq!(cfg.blocks.len(), 2);
    assert_eq!(cfg.blocks[0].successors, vec![NodeId::Exit]);
    assert!(cfg.blocks[1].predecessors.is_empty());
}

#[test]
fn conditional_jump_to_fallthrough_has_one_edge() {
    let cfg = Cfg::build(vec![
        TackyInstr::JumpIfZero(TackyVal::Constant(0), "next".to_string()),
        TackyInstr::Label("next".to_string()),
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    assert_eq!(cfg.blocks.len(), 2);
    assert_eq!(cfg.blocks[0].successors, vec![NodeId::Block(1)]);
    assert_eq!(cfg.blocks[1].predecessors, vec![NodeId::Block(0)]);
}

#[test]
fn indirect_jump_targets_only_label_blocks() {
    let cfg = Cfg::build(vec![
        TackyInstr::JumpIndirect(TackyVal::Var("target".to_string())),
        TackyInstr::Copy {
            src: TackyVal::Constant(1),
            dst: TackyVal::Var("ordinary".to_string()),
        },
        TackyInstr::Label("target".to_string()),
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    assert_eq!(cfg.blocks.len(), 3);
    assert_eq!(cfg.blocks[0].successors, vec![NodeId::Block(2)]);
    assert!(cfg.blocks[1].predecessors.is_empty());
}

#[test]
fn copy_propagation_preserves_temporary_across_intermediate_blocks() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Constant(42),
            dst: v("__rnqcc_tmp.0"),
        },
        TackyInstr::Jump("middle".to_string()),
        TackyInstr::Label("middle".to_string()),
        TackyInstr::Jump("end".to_string()),
        TackyInstr::Label("end".to_string()),
        TackyInstr::Return(v("__rnqcc_tmp.0")),
    ]);
    let types = typed_vars(&[("__rnqcc_tmp.0", CType::Int)]);
    copy_propagation(&mut cfg, &HashSet::new(), &types);
    assert!(cfg
        .to_instructions()
        .contains(&TackyInstr::Return(TackyVal::Constant(42))));
}

#[test]
fn copy_propagation_rewrites_int128_constant_use() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Int128Constant(42),
            dst: v("x"),
        },
        TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: v("x"),
            right: TackyVal::Int128Constant(1),
            dst: v("y"),
        },
        TackyInstr::Return(v("y")),
    ]);
    let types = typed_vars(&[("x", CType::Int128), ("y", CType::Int128)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Binary {
        op: TackyBinaryOp::Add,
        left: TackyVal::Int128Constant(42),
        right: TackyVal::Int128Constant(1),
        dst: v("y"),
    }));
}

#[test]
fn copy_propagation_rewrites_uint128_constant_use() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::UInt128Constant(42),
            dst: v("x"),
        },
        TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: v("x"),
            right: TackyVal::UInt128Constant(1),
            dst: v("y"),
        },
        TackyInstr::Return(v("y")),
    ]);
    let types = typed_vars(&[("x", CType::UInt128), ("y", CType::UInt128)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Binary {
        op: TackyBinaryOp::Add,
        left: TackyVal::UInt128Constant(42),
        right: TackyVal::UInt128Constant(1),
        dst: v("y"),
    }));
}

#[test]
fn copy_propagation_rejects_int128_constant_for_mismatched_dst_type() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Int128Constant(42),
            dst: v("x"),
        },
        TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: v("x"),
            right: TackyVal::Constant(1),
            dst: v("y"),
        },
        TackyInstr::Return(v("y")),
    ]);
    let types = typed_vars(&[("x", CType::Long), ("y", CType::Long)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Binary {
        op: TackyBinaryOp::Add,
        left: v("x"),
        right: TackyVal::Constant(1),
        dst: v("y"),
    }));
}

#[test]
fn copy_propagation_transfers_rewritten_scalar_copy() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("b"),
        },
        TackyInstr::Copy {
            src: v("b"),
            dst: v("c"),
        },
        TackyInstr::Return(v("c")),
    ]);
    let types = typed_vars(&[("a", CType::Int), ("b", CType::Int), ("c", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Return(v("a"))));
}

#[test]
fn copy_propagation_eliminates_rewritten_redundant_scalar_copy() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("c"),
        },
        TackyInstr::Copy {
            src: v("a"),
            dst: v("b"),
        },
        TackyInstr::Copy {
            src: v("b"),
            dst: v("c"),
        },
        TackyInstr::Return(v("c")),
    ]);
    let types = typed_vars(&[("a", CType::Int), ("b", CType::Int), ("c", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    let body = cfg.to_instructions();
    assert_eq!(
        body.iter()
            .filter(|instr| {
                **instr
                    == TackyInstr::Copy {
                        src: v("a"),
                        dst: v("c"),
                    }
            })
            .count(),
        1
    );
    assert!(body.contains(&TackyInstr::Return(v("a"))));
}

#[test]
fn copy_propagation_eliminates_rewritten_self_copy() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("b"),
        },
        TackyInstr::Copy {
            src: v("b"),
            dst: v("a"),
        },
        TackyInstr::Return(v("a")),
    ]);
    let types = typed_vars(&[("a", CType::Int), ("b", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert_eq!(cfg.to_instructions().len(), 2);
}

#[test]
fn copy_propagation_kills_copy_when_label_address_redefines_dst() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("q"),
            dst: v("p"),
        },
        TackyInstr::LoadLabelAddress("target".to_string(), v("p")),
        TackyInstr::Return(v("p")),
    ]);
    let types = typed_vars(&[("p", CType::Pointer), ("q", CType::Pointer)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Return(v("p"))));
}

#[test]
fn copy_propagation_rewrites_jump_indirect_target() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("target"),
            dst: v("tmp"),
        },
        TackyInstr::JumpIndirect(v("tmp")),
    ]);
    let types = typed_vars(&[("target", CType::Pointer), ("tmp", CType::Pointer)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg
        .to_instructions()
        .contains(&TackyInstr::JumpIndirect(v("target"))));
}

#[test]
fn copy_propagation_rewrites_builtin_setjmp_buffer() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("env"),
            dst: v("tmp_env"),
        },
        TackyInstr::BuiltinSetjmp {
            buf: v("tmp_env"),
            dst: v("result"),
            label: "resume".to_string(),
            end_label: "done".to_string(),
        },
    ]);
    let types = typed_vars(&[
        ("env", CType::Pointer),
        ("tmp_env", CType::Pointer),
        ("result", CType::Int),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::BuiltinSetjmp {
        buf: v("env"),
        dst: v("result"),
        label: "resume".to_string(),
        end_label: "done".to_string(),
    }));
}

#[test]
fn copy_propagation_rewrites_builtin_longjmp_operands() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("env"),
            dst: v("tmp_env"),
        },
        TackyInstr::Copy {
            src: v("code"),
            dst: v("tmp_code"),
        },
        TackyInstr::BuiltinLongjmp {
            buf: v("tmp_env"),
            value: v("tmp_code"),
        },
    ]);
    let types = typed_vars(&[
        ("env", CType::Pointer),
        ("tmp_env", CType::Pointer),
        ("code", CType::Int),
        ("tmp_code", CType::Int),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::BuiltinLongjmp {
        buf: v("env"),
        value: v("code"),
    }));
}

#[test]
fn copy_propagation_rewrites_indirect_call_callee() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("callee"),
            dst: v("tmp_callee"),
        },
        TackyInstr::FunCall {
            name: "tmp_callee".to_string(),
            args: vec![v("arg")],
            dst: v("result"),
            stack_arg_indices: HashSet::new(),
            memory_arg_blocks: Vec::new(),
            struct_arg_groups: Vec::new(),
            hfa_arg_groups: Vec::new(),
            aligned_arg_groups: Vec::new(),
            variadic: false,
            fixed_flat_arg_count: 1,
            hidden_return: false,
            indirect: true,
        },
        TackyInstr::Return(v("result")),
    ]);
    let types = typed_vars(&[
        ("callee", CType::Pointer),
        ("tmp_callee", CType::Pointer),
        ("arg", CType::Int),
        ("result", CType::Int),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::FunCall {
        name: "callee".to_string(),
        args: vec![v("arg")],
        dst: v("result"),
        stack_arg_indices: HashSet::new(),
        memory_arg_blocks: Vec::new(),
        struct_arg_groups: Vec::new(),
        hfa_arg_groups: Vec::new(),
        aligned_arg_groups: Vec::new(),
        variadic: false,
        fixed_flat_arg_count: 1,
        hidden_return: false,
        indirect: true,
    }));
}

#[test]
fn copy_propagation_clears_reaching_copies_after_setjmp() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("tmp"),
        },
        TackyInstr::Copy {
            src: v("env"),
            dst: v("tmp_env"),
        },
        TackyInstr::BuiltinSetjmp {
            buf: v("tmp_env"),
            dst: v("setjmp_result"),
            label: "resume".to_string(),
            end_label: "done".to_string(),
        },
        TackyInstr::Return(v("tmp")),
    ]);
    let types = typed_vars(&[
        ("a", CType::Int),
        ("tmp", CType::Int),
        ("env", CType::Pointer),
        ("tmp_env", CType::Pointer),
        ("setjmp_result", CType::Int),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    let body = cfg.to_instructions();
    assert!(body.contains(&TackyInstr::BuiltinSetjmp {
        buf: v("env"),
        dst: v("setjmp_result"),
        label: "resume".to_string(),
        end_label: "done".to_string(),
    }));
    assert!(body.contains(&TackyInstr::Return(v("tmp"))));
}

#[test]
fn copy_propagation_clears_reaching_copies_after_longjmp() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("tmp"),
        },
        TackyInstr::BuiltinLongjmp {
            buf: v("env"),
            value: TackyVal::Constant(1),
        },
        TackyInstr::Return(v("tmp")),
    ]);
    let types = typed_vars(&[
        ("a", CType::Int),
        ("tmp", CType::Int),
        ("env", CType::Pointer),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg
        .to_instructions()
        .contains(&TackyInstr::Return(v("tmp"))));
}

#[test]
fn copy_propagation_clears_reaching_copies_after_va_start() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("tmp"),
        },
        TackyInstr::VaStart { dst: v("ap") },
        TackyInstr::Return(v("tmp")),
    ]);
    let types = typed_vars(&[
        ("a", CType::Int),
        ("tmp", CType::Int),
        ("ap", CType::Pointer),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg
        .to_instructions()
        .contains(&TackyInstr::Return(v("tmp"))));
}

#[test]
fn copy_propagation_clears_reaching_copies_after_unknown_store() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("tmp"),
        },
        TackyInstr::Store {
            volatile: false,
            src: TackyVal::Constant(1),
            dst_ptr: v("p"),
        },
        TackyInstr::Return(v("tmp")),
    ]);
    let types = typed_vars(&[
        ("a", CType::Int),
        ("tmp", CType::Int),
        ("p", CType::Pointer),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg
        .to_instructions()
        .contains(&TackyInstr::Return(v("tmp"))));
}

#[test]
fn copy_propagation_rewrites_int128_constant_in_typed_comparison() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Int128Constant(-5),
            dst: v("x"),
        },
        TackyInstr::Binary {
            op: TackyBinaryOp::LessThan,
            left: v("x"),
            right: TackyVal::Int128Constant(0),
            dst: v("ok"),
        },
        TackyInstr::Return(v("ok")),
    ]);
    let types = typed_vars(&[("x", CType::Int128), ("ok", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Binary {
        op: TackyBinaryOp::LessThan,
        left: TackyVal::Int128Constant(-5),
        right: TackyVal::Int128Constant(0),
        dst: v("ok"),
    }));
}

#[test]
fn copy_propagation_rewrites_uint128_constant_in_typed_shift_right() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::UInt128Constant(1u128 << 127),
            dst: v("x"),
        },
        TackyInstr::Binary {
            op: TackyBinaryOp::ShiftRight,
            left: v("x"),
            right: TackyVal::Constant(64),
            dst: v("y"),
        },
        TackyInstr::Return(v("y")),
    ]);
    let types = typed_vars(&[("x", CType::UInt128), ("y", CType::UInt128)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Binary {
        op: TackyBinaryOp::ShiftRight,
        left: TackyVal::UInt128Constant(1u128 << 127),
        right: TackyVal::Constant(64),
        dst: v("y"),
    }));
}

#[test]
fn copy_propagation_treats_atomic_write_as_alias_barrier() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("a"),
            dst: v("y"),
        },
        TackyInstr::AtomicExchange {
            ptr: v("p"),
            value: TackyVal::Constant(7),
            dst: v("old"),
        },
        TackyInstr::Return(v("y")),
    ]);
    let types = typed_vars(&[
        ("a", CType::Int),
        ("y", CType::Int),
        ("p", CType::Pointer),
        ("old", CType::Int),
    ]);
    let aliased = HashSet::from(["a".to_string()]);

    copy_propagation(&mut cfg, &aliased, &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::Return(v("y"))));
}

#[test]
fn copy_propagation_rewrites_atomic_fetch_operands() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: v("p"),
            dst: v("q"),
        },
        TackyInstr::Copy {
            src: v("x"),
            dst: v("arg"),
        },
        TackyInstr::AtomicFetch {
            op: TackyBinaryOp::Add,
            ptr: v("q"),
            arg: v("arg"),
            return_old: false,
            dst: v("result"),
        },
        TackyInstr::Return(v("result")),
    ]);
    let types = typed_vars(&[
        ("p", CType::Pointer),
        ("q", CType::Pointer),
        ("x", CType::Int),
        ("arg", CType::Int),
        ("result", CType::Int),
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::AtomicFetch {
        op: TackyBinaryOp::Add,
        ptr: v("p"),
        arg: v("x"),
        return_old: false,
        dst: v("result"),
    }));
}

#[test]
fn copy_propagation_rewrites_copy_from_offset_struct_source() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::CopyStruct {
            src_name: "src".to_string(),
            dst_name: "tmp".to_string(),
        },
        TackyInstr::CopyFromOffset {
            src_name: "tmp".to_string(),
            offset: 8,
            dst: v("field"),
        },
        TackyInstr::Return(v("field")),
    ]);
    let types = typed_vars(&[("field", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::CopyFromOffset {
        src_name: "src".to_string(),
        offset: 8,
        dst: v("field"),
    }));
}

#[test]
fn copy_propagation_rewrites_copy_struct_source() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::CopyStruct {
            src_name: "src".to_string(),
            dst_name: "tmp".to_string(),
        },
        TackyInstr::CopyStruct {
            src_name: "tmp".to_string(),
            dst_name: "dst".to_string(),
        },
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &IndexMap::new());

    assert!(cfg.to_instructions().contains(&TackyInstr::CopyStruct {
        src_name: "src".to_string(),
        dst_name: "dst".to_string(),
    }));
}

#[test]
fn copy_propagation_transfers_rewritten_copy_struct() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::CopyStruct {
            src_name: "src".to_string(),
            dst_name: "tmp".to_string(),
        },
        TackyInstr::CopyStruct {
            src_name: "tmp".to_string(),
            dst_name: "dst".to_string(),
        },
        TackyInstr::CopyFromOffset {
            src_name: "dst".to_string(),
            offset: 8,
            dst: v("field"),
        },
    ]);
    let types = typed_vars(&[("field", CType::Int)]);

    copy_propagation(&mut cfg, &HashSet::new(), &types);

    assert!(cfg.to_instructions().contains(&TackyInstr::CopyFromOffset {
        src_name: "src".to_string(),
        offset: 8,
        dst: v("field"),
    }));
}

#[test]
fn copy_propagation_eliminates_reverse_redundant_copy_struct() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::CopyStruct {
            src_name: "src".to_string(),
            dst_name: "tmp".to_string(),
        },
        TackyInstr::CopyStruct {
            src_name: "tmp".to_string(),
            dst_name: "src".to_string(),
        },
    ]);

    copy_propagation(&mut cfg, &HashSet::new(), &IndexMap::new());

    assert_eq!(cfg.to_instructions().len(), 1);
}

#[test]
fn dead_store_elimination_keeps_store_read_by_atomic_exchange() {
    let store_to_aliased = TackyInstr::Copy {
        src: TackyVal::Constant(1),
        dst: v("a"),
    };
    let mut cfg = Cfg::build(vec![
        store_to_aliased.clone(),
        TackyInstr::AtomicExchange {
            ptr: v("p"),
            value: TackyVal::Constant(2),
            dst: v("old"),
        },
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);
    let aliased = HashSet::from(["a".to_string()]);

    dead_store_elimination(&mut cfg, &aliased, &HashSet::new());

    assert!(cfg.to_instructions().contains(&store_to_aliased));
}

#[test]
fn dead_store_elimination_keeps_setjmp_with_unused_result() {
    let setjmp = TackyInstr::BuiltinSetjmp {
        buf: v("env"),
        dst: v("unused_result"),
        label: "resume".to_string(),
        end_label: "done".to_string(),
    };
    let mut cfg = Cfg::build(vec![setjmp.clone(), TackyInstr::Return(v("value"))]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert!(cfg.to_instructions().contains(&setjmp));
}

#[test]
fn dead_store_elimination_removes_dead_copy_to_offset_and_source() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Constant(1),
            dst: v("field"),
        },
        TackyInstr::CopyToOffset {
            src: v("field"),
            dst_name: "agg".to_string(),
            offset: 0,
        },
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert_eq!(
        cfg.to_instructions(),
        vec![TackyInstr::Return(TackyVal::Constant(0))]
    );
}

#[test]
fn dead_store_elimination_keeps_copy_to_offset_read_later() {
    let write = TackyInstr::CopyToOffset {
        src: TackyVal::Constant(1),
        dst_name: "agg".to_string(),
        offset: 0,
    };
    let mut cfg = Cfg::build(vec![
        write.clone(),
        TackyInstr::CopyFromOffset {
            src_name: "agg".to_string(),
            offset: 0,
            dst: v("field"),
        },
        TackyInstr::Return(v("field")),
    ]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert!(cfg.to_instructions().contains(&write));
}

#[test]
fn dead_store_elimination_keeps_copy_to_offset_to_aliased_aggregate() {
    let write = TackyInstr::CopyToOffset {
        src: TackyVal::Constant(1),
        dst_name: "agg".to_string(),
        offset: 0,
    };
    let mut cfg = Cfg::build(vec![
        write.clone(),
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);
    let aliased = HashSet::from(["agg".to_string()]);

    dead_store_elimination(&mut cfg, &aliased, &HashSet::new());

    assert!(cfg.to_instructions().contains(&write));
}

#[test]
fn dead_store_elimination_keeps_copy_to_offset_to_static_aggregate() {
    let write = TackyInstr::CopyToOffset {
        src: TackyVal::Constant(1),
        dst_name: "agg".to_string(),
        offset: 0,
    };
    let mut cfg = Cfg::build(vec![
        write.clone(),
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);
    let statics = HashSet::from(["agg".to_string()]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &statics);

    assert!(cfg.to_instructions().contains(&write));
}

#[test]
fn dead_store_elimination_keeps_aggregate_write_before_unknown_store() {
    let write = TackyInstr::CopyToOffset {
        src: TackyVal::Constant(1),
        dst_name: "agg".to_string(),
        offset: 0,
    };
    let mut cfg = Cfg::build(vec![
        write.clone(),
        TackyInstr::Store {
            volatile: false,
            src: TackyVal::Constant(2),
            dst_ptr: v("p"),
        },
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert!(cfg.to_instructions().contains(&write));
}

#[test]
fn dead_store_elimination_removes_dead_copy_struct_and_source_write() {
    let mut cfg = Cfg::build(vec![
        TackyInstr::CopyToOffset {
            src: TackyVal::Constant(1),
            dst_name: "src".to_string(),
            offset: 0,
        },
        TackyInstr::CopyStruct {
            src_name: "src".to_string(),
            dst_name: "dst".to_string(),
        },
        TackyInstr::Return(TackyVal::Constant(0)),
    ]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert_eq!(
        cfg.to_instructions(),
        vec![TackyInstr::Return(TackyVal::Constant(0))]
    );
}

#[test]
fn dead_store_elimination_keeps_copy_struct_read_later() {
    let copy = TackyInstr::CopyStruct {
        src_name: "src".to_string(),
        dst_name: "dst".to_string(),
    };
    let mut cfg = Cfg::build(vec![
        copy.clone(),
        TackyInstr::CopyFromOffset {
            src_name: "dst".to_string(),
            offset: 0,
            dst: v("field"),
        },
        TackyInstr::Return(v("field")),
    ]);

    dead_store_elimination(&mut cfg, &HashSet::new(), &HashSet::new());

    assert!(cfg.to_instructions().contains(&copy));
}

#[test]
fn copy_propagation_keeps_the_source_type_of_long_double_conversions() {
    let conversion = TackyInstr::Copy {
        src: v("unsigned"),
        dst: v("wide"),
    };
    let mut cfg = Cfg::build(vec![
        TackyInstr::Copy {
            src: TackyVal::Constant(-1),
            dst: v("unsigned"),
        },
        conversion.clone(),
        TackyInstr::Return(v("wide")),
    ]);
    let types = typed_vars(&[("unsigned", CType::UInt), ("wide", CType::LongDouble)]);
    copy_propagation(&mut cfg, &HashSet::new(), &types);
    assert!(cfg.to_instructions().contains(&conversion));
}
