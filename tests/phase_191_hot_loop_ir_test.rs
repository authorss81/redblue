//! Phase 191: hot-loop profiling counters and SSA/IR lowering skeleton.

use redblue::bytecode::ir::{lower_block, verify_function, IrOp, IrTerminator, LowerError};
use redblue::bytecode::vm::{BytecodeVm, LoopLowering};
use redblue::bytecode::{Block, BlockKind, Chunk, Constant, Instruction, Opcode};
use redblue::compile_source;

fn compile(source: &str) -> Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn run_with_threshold(
    source: &str,
    threshold: u32,
) -> (BytecodeVm, Result<redblue::Value, redblue::Error>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_threshold(threshold);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    (vm, result)
}

fn manual_block(code: Vec<Instruction>) -> Block {
    Block {
        name: "manual".to_string(),
        kind: BlockKind::Main,
        arity: 0,
        params: Vec::new(),
        code,
        blocks: Vec::new(),
    }
}

fn instruction(opcode: Opcode, arg: u32, aux: u32) -> Instruction {
    Instruction {
        opcode,
        arg,
        aux,
        line: 1,
    }
}

#[test]
fn hot_loop_triggers_verified_ir_lowering_at_threshold() {
    let source = "set i to 0\n\
         set total to 0\n\
         while i is less than 5\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_threshold(3);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["10".to_string()]);

    assert_eq!(vm.chunk_invocations().len(), 1);
    assert_eq!(vm.chunk_invocations()[0].invocations, 1);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1, "one main block must be profiled");
    assert_eq!(profiles[0].invocations, 1);
    assert_eq!(profiles[0].loops.len(), 1);
    let loop_profile = &profiles[0].loops[0];
    assert_eq!(loop_profile.backedges, 5);
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    assert!(
        matches!(loop_profile.lowering, LoopLowering::Lowered { .. }),
        "the hot loop must have a verified lowered IR: {:?}",
        loop_profile.lowering
    );
}

#[test]
fn edge_threshold_zero_disables_lowering_but_still_counts_backedges() {
    let source = "set i to 0\n\
         set total to 0\n\
         while i is less than 10\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (mut vm, result) = run_with_threshold(source, 0);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["45".to_string()]);
    assert_eq!(vm.hot_loop_threshold(), 0);
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].loops.len(), 1);
    assert_eq!(profiles[0].loops[0].backedges, 10);
    assert_eq!(profiles[0].loops[0].lowering, LoopLowering::Pending);
}

#[test]
fn edge_zero_iteration_loops_never_reach_the_threshold() {
    let source = "set total to 0\n\
         while total is less than 0\n\
             set total to total + 1\n\
         end\n\
         repeat 0 times\n\
             set total to total + 1\n\
         end\n\
         for each i from 1 to 0\n\
             set total to total + i\n\
         end\n\
         say total\n";
    let (mut vm, result) = run_with_threshold(source, 1);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["0".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(
        profiles[0].loops.len(),
        3,
        "all three loops must be counted"
    );
    for loop_profile in &profiles[0].loops {
        assert_eq!(loop_profile.backedges, 0);
        assert_eq!(loop_profile.lowering, LoopLowering::Pending);
    }
}

#[test]
fn unsupported_opcodes_fall_back_cleanly_to_the_vm_interpreter() {
    let source = "set total to 0\n\
         repeat 5 times\n\
             set total to total + 1\n\
         end\n\
         set unused to [1, 2, 3]\n\
         say total\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_threshold(2);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    assert!(result.is_ok(), "program must still run: {result:?}");
    assert_eq!(vm.take_output(), vec!["5".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 1);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    let lowering = &profiles[0].loops[0].lowering;
    match lowering {
        LoopLowering::Fallback { reason } => {
            assert!(
                reason.contains("BUILD_LIST"),
                "fallback must name the unsupported opcode: {reason}"
            );
        }
        other => panic!("expected a clean fallback, got {other:?}"),
    }

    let direct = lower_block(&chunk.main, &chunk.constants);
    assert!(
        matches!(
            direct,
            Err(LowerError::UnsupportedOpcode {
                opcode: Opcode::BuildList,
                ..
            })
        ),
        "direct lowering must refuse BUILD_LIST: {direct:?}"
    );
}

#[test]
fn edge_lowering_rejects_malformed_bytecode_cleanly() {
    let unsupported = lower_block(
        &manual_block(vec![instruction(Opcode::Call, 0, 0)]),
        &[Constant::Nothing],
    );
    assert!(
        matches!(
            unsupported,
            Err(LowerError::UnsupportedOpcode {
                opcode: Opcode::Call,
                ..
            })
        ),
        "CALL must be refused as unsupported: {unsupported:?}"
    );

    let jump = lower_block(&manual_block(vec![instruction(Opcode::Jump, 99, 0)]), &[]);
    assert!(
        matches!(
            jump,
            Err(LowerError::JumpTargetOutOfBounds {
                target: 99,
                len: 1,
                ..
            })
        ),
        "out-of-range jump must be a clean error: {jump:?}"
    );

    let constant = lower_block(
        &manual_block(vec![instruction(Opcode::PushConst, 7, 0)]),
        &[],
    );
    assert!(
        matches!(
            constant,
            Err(LowerError::ConstantOutOfBounds {
                index: 7,
                len: 0,
                ..
            })
        ),
        "out-of-range constant must be a clean error: {constant:?}"
    );

    let underflow = lower_block(&manual_block(vec![instruction(Opcode::Add, 0, 0)]), &[]);
    assert!(
        matches!(
            underflow,
            Err(LowerError::StackUnderflow {
                opcode: Opcode::Add,
                needed: 2,
                available: 0,
                ..
            })
        ),
        "an empty operand stack must be refused, not panic: {underflow:?}"
    );
}

#[test]
fn edge_ssa_lowering_builds_verified_phis_and_rejects_tampered_ir() {
    let constants = vec![
        Constant::Number(0.0),
        Constant::Number(1.0),
        Constant::Number(2.0),
        Constant::Number(3.0),
    ];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::PushConst, 1, 0),
        instruction(Opcode::JumpIfFalse, 5, 0),
        instruction(Opcode::PushConst, 2, 0),
        instruction(Opcode::Jump, 6, 0),
        instruction(Opcode::PushConst, 3, 0),
        instruction(Opcode::Pop, 0, 0),
        instruction(Opcode::Pop, 0, 0),
    ]);
    let mut ir = lower_block(&block, &constants)
        .unwrap_or_else(|error| panic!("manual branch block must lower: {error}"));
    assert!(verify_function(&ir).is_ok());
    assert_eq!(ir.value_count, 8);

    let merge = ir
        .blocks
        .iter()
        .find(|candidate| candidate.offset == 6)
        .unwrap_or_else(|| panic!("merge block at offset 6 must exist: {:?}", ir.blocks));
    assert_eq!(merge.stack_depth, 2);
    assert_eq!(merge.phis.len(), 2);
    for phi in &merge.phis {
        assert_eq!(phi.inputs.len(), 2);
        assert_eq!(
            phi.inputs.iter().map(|(pred, _)| *pred).collect::<Vec<_>>(),
            {
                let mut preds = vec![1, 2];
                preds.sort_unstable();
                preds
            }
        );
    }
    assert!(ir
        .blocks
        .iter()
        .any(|candidate| matches!(candidate.terminator, IrTerminator::Branch { .. })));
    assert!(ir
        .blocks
        .iter()
        .flat_map(|candidate| candidate.instructions.iter())
        .any(|instruction| matches!(instruction.op, IrOp::Const(0))));

    if let Some(instruction) = ir
        .blocks
        .iter_mut()
        .flat_map(|candidate| candidate.instructions.iter_mut())
        .find(|instruction| matches!(instruction.op, IrOp::Pop(_)))
    {
        if let IrOp::Pop(value) = &mut instruction.op {
            *value = 999;
        }
    }
    let tampered = verify_function(&ir);
    assert!(
        matches!(tampered, Err(LowerError::Verification(_))),
        "a stale use past value_count must fail verification: {tampered:?}"
    );
}

#[test]
fn edge_empty_and_singleton_blocks_lower_without_values() {
    let empty = manual_block(Vec::new());
    let lowered = lower_block(&empty, &[]).expect("an empty block is a valid lowered function");
    assert_eq!(lowered.blocks.len(), 1);
    assert_eq!(lowered.value_count, 0);
    assert_eq!(lowered.blocks[0].stack_depth, 0);
    assert!(lowered.blocks[0].phis.is_empty());
    assert_eq!(lowered.blocks[0].terminator, IrTerminator::Return(None));
    assert!(verify_function(&lowered).is_ok());

    let singleton = manual_block(vec![instruction(Opcode::PushConst, 0, 0)]);
    let lowered =
        lower_block(&singleton, &[Constant::Nothing]).expect("a single constant block must lower");
    assert_eq!(lowered.blocks.len(), 1);
    assert_eq!(lowered.value_count, 1);
    assert_eq!(lowered.blocks[0].instructions.len(), 1);
    assert_eq!(lowered.blocks[0].instructions[0].result, Some(0));
    assert_eq!(lowered.blocks[0].terminator, IrTerminator::Return(Some(0)));
    assert!(verify_function(&lowered).is_ok());
}

#[test]
fn edge_repeat_loop_backward_jump_counts_and_lowers() {
    let source = "set total to 0\n\
         repeat 4 times\n\
             set total to total + 1\n\
         end\n\
         say total\n";
    let (mut vm, result) = run_with_threshold(source, 2);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["4".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 1);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles[0].loops.len(), 1);
    assert_eq!(profiles[0].loops[0].backedges, 4);
    assert!(matches!(
        profiles[0].loops[0].lowering,
        LoopLowering::Lowered { .. }
    ));
}

#[test]
fn edge_for_each_loop_with_drop_lowers_cleanly() {
    let source = "set total to 0\n\
         for each i from 1 to 4\n\
             set total to total + i\n\
         end\n\
         say total\n";
    let (mut vm, result) = run_with_threshold(source, 2);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["10".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles[0].loops[0].backedges, 4);
    assert!(matches!(
        profiles[0].loops[0].lowering,
        LoopLowering::Lowered { .. }
    ));
}

#[test]
fn edge_hot_loop_lowering_does_not_mutate_observable_execution() {
    let source = "set i to 0\n\
         while i is less than 10\n\
             set i to i + 1\n\
             if i is 5 then\n\
                 say 1 / 0\n\
             end\n\
         end\n";
    let (mut disabled_vm, disabled_result) = run_with_threshold(source, 0);
    let (mut active_vm, active_result) = run_with_threshold(source, 2);
    assert_eq!(active_vm.hot_loops_lowered(), 1);
    assert_eq!(disabled_vm.hot_loops_lowered(), 0);

    let disabled_error = disabled_result
        .as_ref()
        .expect_err("the program must fail on division by zero");
    let active_error = active_result
        .as_ref()
        .expect_err("the lowered run must fail at the same point");
    assert_eq!(
        (disabled_error.label(), disabled_error.message()),
        (active_error.label(), active_error.message())
    );
    assert_eq!(disabled_vm.take_output(), active_vm.take_output());
}

#[test]
fn edge_profile_counters_reset_at_the_start_of_each_run() {
    let source = "set i to 0\n\
         while i is less than 3\n\
             set i to i + 1\n\
         end\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_threshold(2);
    vm.set_echo(false);
    assert!(vm.run(&chunk).is_ok());
    assert_eq!(vm.hot_loop_profiles()[0].loops[0].backedges, 3);
    assert_eq!(vm.hot_loops_lowered(), 1);

    assert!(vm.run(&chunk).is_ok());
    assert_eq!(vm.chunk_invocations().len(), 1);
    assert_eq!(vm.hot_loop_profiles().len(), 1);
    assert_eq!(vm.hot_loop_profiles()[0].invocations, 1);
    assert_eq!(vm.hot_loop_profiles()[0].loops[0].backedges, 3);
    assert_eq!(vm.hot_loops_lowered(), 1);
}
