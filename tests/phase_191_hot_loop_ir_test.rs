//! Phase 191: hot-loop profiling counters and SSA/IR lowering skeleton.

use redblue::bytecode::ir::{
    lower_block, verify_function, IrBlock, IrFunction, IrInstruction, IrOp, IrPhi, IrTerminator,
    LowerError, MAX_LOWERED_BLOCKS, MAX_LOWERED_INSTRUCTIONS,
};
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
        column: 1,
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
    verify_function(&ir).expect("lowered branch IR must verify");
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

    let pop = ir
        .blocks
        .iter_mut()
        .flat_map(|candidate| candidate.instructions.iter_mut())
        .find(|instruction| matches!(instruction.op, IrOp::Pop(_)))
        .expect("branch block must contain a Pop");
    let IrOp::Pop(value) = &mut pop.op else {
        panic!("selected branch instruction must be a Pop");
    };
    *value = 999;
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
    verify_function(&lowered).expect("empty lowered block must verify");

    let singleton = manual_block(vec![instruction(Opcode::PushConst, 0, 0)]);
    let lowered =
        lower_block(&singleton, &[Constant::Nothing]).expect("a single constant block must lower");
    assert_eq!(lowered.blocks.len(), 1);
    assert_eq!(lowered.value_count, 1);
    assert_eq!(lowered.blocks[0].instructions.len(), 1);
    assert_eq!(lowered.blocks[0].instructions[0].result, Some(0));
    assert_eq!(lowered.blocks[0].terminator, IrTerminator::Return(Some(0)));
    verify_function(&lowered).expect("singleton lowered block must verify");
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

#[test]
fn edge_lowering_rejects_stack_depth_mismatch_at_a_merge() {
    let constants = vec![Constant::Number(0.0), Constant::Number(1.0)];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::JumpIfFalse, 4, 0),
        instruction(Opcode::PushConst, 1, 0),
        instruction(Opcode::Jump, 4, 0),
        instruction(Opcode::Nop, 0, 0),
    ]);
    let result = lower_block(&block, &constants);
    assert!(
        result.is_err(),
        "paths merging with different stack depths must be rejected: {result:?}"
    );
    assert!(
        matches!(
            result,
            Err(LowerError::StackDepthMismatch {
                block: 2,
                offset: 4,
                expected: 0,
                found: 1,
            })
        ),
        "the error must name the merge block and the conflicting heights: {result:?}"
    );
}

#[test]
fn edge_threshold_one_lowers_on_a_single_backedge() {
    let source = "set i to 0\n\
         while i is less than 1\n\
             set i to i + 1\n\
         end\n\
         say i\n";
    let (mut vm, result) = run_with_threshold(source, 1);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["1".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].loops.len(), 1);
    assert_eq!(profiles[0].loops[0].backedges, 1);
    assert!(matches!(
        profiles[0].loops[0].lowering,
        LoopLowering::Lowered { .. }
    ));
}

#[test]
fn edge_nested_loops_are_profiled_and_lowered_independently() {
    let source = "set i to 0\n\
         set total to 0\n\
         while i is less than 2\n\
             set j to 0\n\
             while j is less than 3\n\
                 set total to total + 1\n\
                 set j to j + 1\n\
             end\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (mut vm, result) = run_with_threshold(source, 2);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["6".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 2);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].loops.len(), 2);
    let mut backedges: Vec<u64> = profiles[0]
        .loops
        .iter()
        .map(|loop_profile| loop_profile.backedges)
        .collect();
    backedges.sort_unstable();
    assert_eq!(
        backedges,
        vec![2, 6],
        "outer and inner loops must keep independent backedge counts"
    );
    for loop_profile in &profiles[0].loops {
        assert!(
            matches!(loop_profile.lowering, LoopLowering::Lowered { .. }),
            "each hot loop must be lowered independently: {loop_profile:?}"
        );
    }
}

#[test]
fn edge_oversized_hot_block_falls_back_within_bounded_work() {
    let source = "set i to 0\n\
         while i is less than 3\n\
             set i to i + 1\n\
         end\n\
         say i\n";
    let mut chunk = compile(source);
    while chunk.main.code.len() <= MAX_LOWERED_INSTRUCTIONS {
        chunk.main.code.push(instruction(Opcode::Nop, 0, 0));
    }
    let mut vm = BytecodeVm::with_hot_loop_threshold(1);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    assert!(result.is_ok(), "program must still run: {result:?}");
    assert_eq!(vm.take_output(), vec!["3".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 1);
    let profiles = vm.hot_loop_profiles();
    match &profiles[0].loops[0].lowering {
        LoopLowering::Fallback { reason } => assert!(
            reason.contains("lowering limits"),
            "fallback must explain the size cap: {reason}"
        ),
        other => panic!("oversized block must fall back, got {other:?}"),
    }

    let direct = lower_block(&chunk.main, &chunk.constants);
    assert!(
        matches!(
            direct,
            Err(LowerError::TooLarge {
                instructions,
                max_instructions,
                ..
            }) if instructions == chunk.main.code.len()
                && max_instructions == MAX_LOWERED_INSTRUCTIONS
        ),
        "direct lowering must refuse an oversized block: {direct:?}"
    );
}

#[test]
fn edge_block_count_limit_refuses_lowering_before_verification() {
    let mut code = vec![instruction(Opcode::Nop, 0, 0)];
    for _ in 0..=MAX_LOWERED_BLOCKS {
        code.push(instruction(Opcode::JumpIfFalse, 0, 0));
    }
    let result = lower_block(&manual_block(code), &[]);
    assert!(
        matches!(
            result,
            Err(LowerError::TooLarge {
                blocks,
                max_blocks,
                ..
            }) if blocks > max_blocks && max_blocks == MAX_LOWERED_BLOCKS
        ),
        "a block past the basic-block limit must be refused: {result:?}"
    );
}

#[test]
fn edge_verifier_rejects_a_use_not_dominated_by_its_definition() {
    let make_instruction = |offset: u32, result| IrInstruction {
        offset,
        result: Some(result),
        op: IrOp::Const(0),
    };
    let function = IrFunction {
        name: "dominance".to_string(),
        value_count: 3,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![make_instruction(0, 0)],
                terminator: IrTerminator::Branch {
                    condition: 0,
                    if_true: 1,
                    if_false: 2,
                },
            },
            IrBlock {
                id: 1,
                offset: 1,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![make_instruction(1, 1)],
                terminator: IrTerminator::Jump(3),
            },
            IrBlock {
                id: 2,
                offset: 2,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![make_instruction(2, 2)],
                terminator: IrTerminator::Jump(3),
            },
            IrBlock {
                id: 3,
                offset: 3,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: IrTerminator::Return(Some(1)),
            },
        ],
    };
    let result = verify_function(&function);
    assert!(
        matches!(
            &result,
            Err(LowerError::Verification(message)) if message.contains("does not dominate")
        ),
        "a use in a sibling branch must fail dominance verification: {result:?}"
    );
}

#[test]
fn edge_verifier_rejects_value_count_above_definition_sites_without_allocating() {
    let function = IrFunction {
        name: "oversized_value_count".to_string(),
        value_count: u32::MAX,
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![IrInstruction {
                offset: 0,
                result: Some(0),
                op: IrOp::Const(0),
            }],
            terminator: IrTerminator::Return(Some(0)),
        }],
    };
    let result = verify_function(&function);
    assert!(
        matches!(
            &result,
            Err(LowerError::Verification(message)) if message.contains("value_count")
        ),
        "value_count above the number of definition sites must be refused before allocation: {result:?}"
    );
}

#[test]
fn edge_dead_code_after_return_still_lowers_hot_loop() {
    let source = "to compute(x)\n\
         if x is greater than 0 then\n\
             return 1\n\
             if x is 2 then\n\
                 say \"unreachable\"\n\
             end\n\
         end\n\
         set i to 0\n\
         while i is less than 5\n\
             set i to i + 1\n\
         end\n\
         give back i\n\
     end\n\
     say compute(1)\n\
     say compute(0)\n";
    let (mut vm, result) = run_with_threshold(source, 2);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["1".to_string(), "5".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    let compute_profile = profiles
        .iter()
        .find(|profile| !profile.loops.is_empty())
        .unwrap_or_else(|| panic!("compute block must be profiled: {profiles:?}"));
    assert_eq!(compute_profile.invocations, 2);
    assert_eq!(compute_profile.loops.len(), 1);
    assert_eq!(compute_profile.loops[0].backedges, 5);
    assert!(
        matches!(
            compute_profile.loops[0].lowering,
            LoopLowering::Lowered { .. }
        ),
        "dead code after a return must not abort lowering: {:?}",
        compute_profile.loops[0].lowering
    );
}

#[test]
fn edge_lowering_skips_unreachable_blocks_after_return() {
    let constants = vec![Constant::Number(0.0)];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::Return, 0, 0),
        instruction(Opcode::JumpIfFalse, 4, 0),
        instruction(Opcode::Nop, 0, 0),
        instruction(Opcode::Nop, 0, 0),
    ]);
    let lowered = lower_block(&block, &constants)
        .unwrap_or_else(|error| panic!("dead code after return must lower: {error}"));
    assert_eq!(lowered.blocks.len(), 4);
    assert_eq!(lowered.blocks[0].instructions.len(), 1);
    assert_eq!(lowered.blocks[0].terminator, IrTerminator::Return(Some(0)));
    for dead in lowered.blocks.iter().skip(1) {
        assert_eq!(dead.stack_depth, 0);
        assert!(dead.phis.is_empty());
        assert!(
            dead.instructions.is_empty(),
            "unreachable block {} must emit no instructions",
            dead.id
        );
        assert_eq!(dead.terminator, IrTerminator::Return(None));
    }
    assert!(
        verify_function(&lowered).is_ok(),
        "the lowered function with skipped dead blocks must verify"
    );
}

#[test]
fn edge_verifier_rejects_unreachable_use_without_dominator() {
    let function = IrFunction {
        name: "dead_use".to_string(),
        value_count: 1,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![IrInstruction {
                    offset: 0,
                    result: Some(0),
                    op: IrOp::Const(0),
                }],
                terminator: IrTerminator::Return(None),
            },
            IrBlock {
                id: 1,
                offset: 1,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![IrInstruction {
                    offset: 1,
                    result: None,
                    op: IrOp::Say(0),
                }],
                terminator: IrTerminator::Return(None),
            },
        ],
    };
    let result = verify_function(&function);
    assert!(
        matches!(
            &result,
            Err(LowerError::Verification(message)) if message.contains("does not dominate")
        ),
        "an unreachable block cannot use a value from another block: {result:?}"
    );
}

#[test]
fn edge_hot_loop_profiling_off_skips_counters() {
    let source = "set i to 0\n\
         while i is less than 3\n\
             set i to i + 1\n\
         end\n\
         say i\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_profiling(false);
    vm.set_hot_loop_threshold(1);
    vm.set_echo(false);
    assert!(!vm.hot_loop_profiling());
    let result = vm.run(&chunk);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["3".to_string()]);
    assert!(vm.chunk_invocations().is_empty());
    assert!(vm.hot_loop_profiles().is_empty());
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);

    vm.set_hot_loop_profiling(true);
    assert!(vm.hot_loop_profiling());
    let result = vm.run(&chunk);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_profiles()[0].loops[0].backedges, 3);
}

#[test]
fn edge_backward_jump_if_false_to_store_is_not_a_loop_variable() {
    let constants = vec![Constant::Number(0.0)];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::Store, 0, 0),
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::JumpIfFalse, 1, 0),
        instruction(Opcode::Return, 0, 0),
    ]);
    let lowered = lower_block(&block, &constants)
        .unwrap_or_else(|error| panic!("manual repeat-shaped block must lower: {error}"));
    verify_function(&lowered).expect("lowered IR must verify");
    let store = lowered
        .blocks
        .iter()
        .flat_map(|candidate| candidate.instructions.iter())
        .find(|candidate| candidate.offset == 1)
        .unwrap_or_else(|| panic!("store at offset 1 must exist: {:?}", lowered.blocks));
    assert!(
        matches!(store.op, IrOp::Store { name: 0, .. }),
        "a JumpIfFalse backedge must not mark a STORE as a loop variable: {:?}",
        store.op
    );
    assert!(
        !lowered
            .blocks
            .iter()
            .flat_map(|candidate| candidate.instructions.iter())
            .any(|candidate| matches!(candidate.op, IrOp::StoreLoopVariable(_))),
        "no StoreLoopVariable may be emitted for a JumpIfFalse backedge"
    );
}

#[test]
fn edge_backward_jump_to_plain_store_is_not_a_loop_variable() {
    let constants = vec![Constant::Number(0.0)];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::Store, 0, 0),
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::Jump, 1, 0),
    ]);
    let lowered = lower_block(&block, &constants)
        .unwrap_or_else(|error| panic!("manual backward-jump block must lower: {error}"));
    verify_function(&lowered).expect("lowered IR must verify");
    let store = lowered
        .blocks
        .iter()
        .flat_map(|candidate| candidate.instructions.iter())
        .find(|candidate| candidate.offset == 1)
        .unwrap_or_else(|| panic!("store at offset 1 must exist: {:?}", lowered.blocks));
    assert!(
        matches!(store.op, IrOp::Store { name: 0, .. }),
        "a STORE not preceded by GET_ITER/GET_RANGE must stay a plain Store: {:?}",
        store.op
    );
}

#[test]
fn edge_iterator_loop_store_is_classified_as_loop_variable() {
    let constants = vec![Constant::Number(0.0)];
    let block = manual_block(vec![
        instruction(Opcode::PushConst, 0, 0),
        instruction(Opcode::GetIter, 0, 0),
        instruction(Opcode::Store, 0, 0),
        instruction(Opcode::Nop, 0, 0),
        instruction(Opcode::Jump, 2, 0),
    ]);
    let lowered = lower_block(&block, &constants)
        .unwrap_or_else(|error| panic!("manual iterator-loop block must lower: {error}"));
    verify_function(&lowered).expect("lowered IR must verify");
    let store = lowered
        .blocks
        .iter()
        .flat_map(|candidate| candidate.instructions.iter())
        .find(|candidate| candidate.offset == 2)
        .unwrap_or_else(|| panic!("store at offset 2 must exist: {:?}", lowered.blocks));
    assert!(
        matches!(store.op, IrOp::StoreLoopVariable(0)),
        "a STORE immediately below GET_ITER targeted by a backward Jump must be a loop variable: {:?}",
        store.op
    );
}

#[test]
fn edge_verifier_rejects_block_ids_not_matching_their_position() {
    let function = IrFunction {
        name: "duplicate_block_id".to_string(),
        value_count: 0,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: IrTerminator::Return(None),
            },
            IrBlock {
                id: 0,
                offset: 1,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: IrTerminator::Return(None),
            },
        ],
    };
    let result = verify_function(&function);
    assert!(
        result.is_err(),
        "a block id that does not match its slot must fail verification: {result:?}"
    );
    assert!(
        matches!(
            &result,
            Err(LowerError::Verification(message))
                if message.contains("block at index 1 has id 0")
        ),
        "a block id that does not match its slot must fail verification: {result:?}"
    );
}

#[test]
fn edge_verifier_rejects_phi_with_missing_predecessor_input() {
    let function = IrFunction {
        name: "missing_phi_input".to_string(),
        value_count: 2,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![IrInstruction {
                    offset: 0,
                    result: Some(0),
                    op: IrOp::Const(0),
                }],
                terminator: IrTerminator::Branch {
                    condition: 0,
                    if_true: 1,
                    if_false: 1,
                },
            },
            IrBlock {
                id: 1,
                offset: 1,
                stack_depth: 1,
                phis: vec![IrPhi {
                    result: 1,
                    inputs: Vec::new(),
                }],
                instructions: Vec::new(),
                terminator: IrTerminator::Return(Some(1)),
            },
        ],
    };
    let result = verify_function(&function);
    assert!(
        result.is_err(),
        "a phi with fewer inputs than predecessors must fail verification: {result:?}"
    );
    assert!(
        matches!(
            &result,
            Err(LowerError::Verification(message))
                if message.contains("has 0 input(s) for 1 predecessor(s)")
        ),
        "a phi with fewer inputs than predecessors must fail verification: {result:?}"
    );
}

#[test]
fn edge_function_chunk_invocations_are_counted_across_calls() {
    let source = "to sum_to(limit)\n\
         set i to 0\n\
         set total to 0\n\
         while i is less than limit\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         give back total\n\
     end\n\
     say sum_to(3)\n\
     say sum_to(4)\n";
    let (mut vm, result) = run_with_threshold(source, 3);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["3".to_string(), "6".to_string()]);
    assert_eq!(vm.hot_loops_lowered(), 1);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    assert_eq!(vm.chunk_invocations().len(), 1);
    assert_eq!(vm.chunk_invocations()[0].invocations, 1);
    let sum_to = vm
        .hot_loop_profiles()
        .iter()
        .find(|profile| profile.name == "sum_to")
        .unwrap_or_else(|| panic!("sum_to block must be profiled"));
    assert_eq!(sum_to.invocations, 2);
    assert_eq!(sum_to.loops.len(), 1);
    assert_eq!(sum_to.loops[0].backedges, 7);
    assert!(matches!(
        sum_to.loops[0].lowering,
        LoopLowering::Lowered { .. }
    ));
}

#[test]
fn edge_threshold_u32_max_leaves_hot_loop_pending() {
    let source = "set i to 0\n\
         while i is less than 3\n\
             set i to i + 1\n\
         end\n\
         say i\n";
    let (mut vm, result) = run_with_threshold(source, u32::MAX);
    assert!(result.is_ok(), "program must run: {result:?}");
    assert_eq!(vm.take_output(), vec!["3".to_string()]);
    assert_eq!(vm.hot_loop_threshold(), u32::MAX);
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].loops[0].backedges, 3);
    assert_eq!(profiles[0].loops[0].lowering, LoopLowering::Pending);
}

#[test]
fn edge_manual_say_on_empty_stack_is_rejected() {
    let result = lower_block(&manual_block(vec![instruction(Opcode::Say, 0, 0)]), &[]);
    assert!(
        result.is_err(),
        "SAY with an empty operand stack must be refused: {result:?}"
    );
    assert!(
        matches!(
            result,
            Err(LowerError::StackUnderflow {
                opcode: Opcode::Say,
                needed: 1,
                available: 0,
                ..
            })
        ),
        "SAY with an empty operand stack must report StackUnderflow: {result:?}"
    );
}

#[test]
fn edge_empty_source_program_profiles_without_loops() {
    let source = "";
    let (mut vm, result) = run_with_threshold(source, 1);
    assert!(result.is_ok(), "empty program must run: {result:?}");
    assert!(vm.take_output().is_empty());
    assert_eq!(vm.hot_loops_lowered(), 0);
    assert_eq!(vm.hot_loop_lowering_fallbacks(), 0);
    let profiles = vm.hot_loop_profiles();
    assert!(
        profiles.is_empty(),
        "an empty program has no blocks to profile: {profiles:?}"
    );
}
