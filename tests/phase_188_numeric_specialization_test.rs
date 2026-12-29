//! Phase 188: type-specialized numeric fast paths (`ADD_INT` / `ADD_NUM`).
//!
//! A hot loop that adds numbers used to dispatch the full dynamic
//! `runtime::binary_op` match on every iteration. These tests pin the
//! observable behaviour of the specialized opcodes: a monomorphic numeric loop
//! takes the fast path, a mid-loop type switch or integer overflow falls back
//! to the generic operation without a wrong answer, and a hand-built chunk
//! containing either opcode keeps the generic failure messages.

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{disassemble, Chunk, Instruction, Opcode};
use redblue::{compile_source, Error, Value, ValueKind};

fn compile(source: &str) -> Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn run_chunk(chunk: &Chunk) -> (BytecodeVm, Result<Value, Error>) {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(chunk);
    (vm, result)
}

fn run(source: &str) -> BytecodeVm {
    let chunk = compile(source);
    let (vm, result) = run_chunk(&chunk);
    result.unwrap_or_else(|error| panic!("{source:?} must run: {error}"));
    vm
}

/// Replaces the first generic `ADD` in `main` with `opcode`.
fn replace_first_add(chunk: &mut Chunk, opcode: Opcode) {
    let instruction = chunk
        .main
        .code
        .iter_mut()
        .find(|instruction| instruction.opcode == Opcode::Add)
        .unwrap_or_else(|| panic!("the program must contain an ADD to replace"));
    instruction.opcode = opcode;
}

#[test]
fn hot_numeric_loop_uses_the_specialized_add_fast_path() {
    let mut vm = run("set total to 0\n\
         for each i from 1 to 1000\n\
             set total to total + i\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["500500".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "a monomorphic integer loop must specialize its ADD site: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_mid_loop_type_switch_from_int_to_float_falls_back_safely() {
    let source = "set total to 0\n\
         set value to 1\n\
         set turn to 0\n\
         repeat 100 times\n\
             set turn to turn + 1\n\
             set total to total + value\n\
             if turn is 20 then\n\
                 set value to 0.5\n\
             end\n\
         end\n\
         say total\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["60".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the integer turns must have specialized the site"
    );
    assert!(
        vm.numeric_fast_path_fallbacks() >= 1,
        "the mid-loop switch to a float must trip the ADD_INT guard: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_mid_loop_type_switch_from_int_to_text_falls_back_safely() {
    let source = "set a to 1\n\
         set b to 2\n\
         set out to 0\n\
         set turn to 0\n\
         repeat 100 times\n\
             set turn to turn + 1\n\
             set out to a + b\n\
             if turn is 20 then\n\
                 set a to \"x\"\n\
                 set b to \"y\"\n\
             end\n\
         end\n\
         say out\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["xy".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the numeric turns must have specialized the site"
    );
    assert!(
        vm.numeric_fast_path_fallbacks() >= 1,
        "the mid-loop switch to text must trip the ADD_INT guard: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_integer_overflow_past_i64_falls_back_without_a_wrong_answer() {
    let source = "set x to 0\n\
         set step to 1\n\
         set turn to 0\n\
         repeat 40 times\n\
             set turn to turn + 1\n\
             if turn is 20 then\n\
                 set x to 4611686018427387904\n\
                 set step to 4611686018427387904\n\
             end\n\
             set x to x + step\n\
         end\n\
         x\n";
    let chunk = compile(source);
    let (vm, result) = run_chunk(&chunk);
    let value = result.expect("the loop must finish with the finite f64 sum");
    let expected = redblue::run_source_value(source).expect("the tree-walking VM must agree");

    assert_eq!(
        value.to_string(),
        expected.to_string(),
        "the overflow fallback must give the exact generic f64 result"
    );
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the small-integer prefix must specialize the ADD site"
    );
    assert!(
        vm.numeric_fast_path_fallbacks() >= 1,
        "crossing i64::MAX must fall back to the generic path: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_negative_zero_and_precision_boundary_add() {
    for (literal, turns) in [("-0.0", 12), ("4503599627370497", 10)] {
        let source = format!(
            "set x to {literal}\n\
             repeat {turns} times\n\
                 set x to x + x\n\
             end\n\
             x\n"
        );
        let chunk = compile(&source);
        let (vm, result) = run_chunk(&chunk);
        let value = result.unwrap_or_else(|error| panic!("{literal} loop must run: {error}"));
        let expected = redblue::run_source_value(&source).expect("the tree-walking VM must agree");

        assert_eq!(
            value.to_string(),
            expected.to_string(),
            "{literal}: the specialized loop must preserve the exact numeric result"
        );
        if literal == "-0.0" {
            let (ValueKind::Number(number), ValueKind::Number(walked)) =
                (value.kind(), expected.kind())
            else {
                panic!("{literal}: the loop must answer with a number");
            };
            assert!(
                number.is_sign_negative() && walked.is_sign_negative(),
                "negative zero must keep its sign through the specialized addition"
            );
        }
        assert!(
            vm.numeric_fast_path_hits() > 0,
            "{literal}: a >=9-turn numeric loop must execute a specialized ADD: hits={} fallbacks={}",
            vm.numeric_fast_path_hits(),
            vm.numeric_fast_path_fallbacks()
        );
    }
}

#[test]
fn edge_non_finite_float_sum_falls_back_to_the_generic_error() {
    let source = "set x to 1e308\n\
         set step to 5e306\n\
         repeat 20 times\n\
             set x to x + step\n\
         end\n\
         x\n";
    let chunk = compile(source);
    let (vm, result) = run_chunk(&chunk);

    let error = result.expect_err("a sum past f64::MAX must fail, not become infinity");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "the failure kind must stay Runtime: {error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("infinity is not a finite number"),
        "the generic number refusal must be preserved, got: {error}"
    );
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the finite prefix must take the ADD_NUM fast path"
    );
    assert!(
        vm.numeric_fast_path_fallbacks() >= 1,
        "the overflowing sum must fall back before refusing: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_singleton_and_empty_loops_stay_generic_and_correct() {
    for (turns, expected) in [("0", "0"), ("1", "1"), ("8", "8")] {
        let source = format!(
            "set total to 0\nrepeat {turns} times\n    set total to total + 1\nend\nsay total\n"
        );
        let mut vm = run(&source);
        assert_eq!(vm.take_output(), vec![expected.to_string()]);
        assert_eq!(
            vm.numeric_fast_path_hits(),
            0,
            "a loop of {turns} turns is not hot enough to specialize"
        );
    }

    let mut vm = run("set total to 0\n\
         repeat 9 times\n\
             set total to total + 1\n\
         end\n\
         say total\n");
    assert_eq!(vm.take_output(), vec!["9".to_string()]);
    assert_eq!(
        vm.numeric_fast_path_hits(),
        1,
        "the ninth turn is the first specialized execution"
    );
}

#[test]
fn edge_nested_numeric_loops_specialize_without_drifting() {
    let source = "set total to 0\n\
         for each i from 1 to 100\n\
             for each j from 1 to 10\n\
                 set total to total + i + j\n\
             end\n\
         end\n\
         say total\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["56000".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the inner loop's additions must specialize"
    );
}

#[test]
fn edge_add_int_and_add_num_round_trip_and_use_fast_paths() {
    for (source, opcode, mnemonic, expected) in [
        (
            "set a to 2\nset b to 3\nsay a + b\n",
            Opcode::AddInt,
            "ADD_INT",
            "5",
        ),
        (
            "set a to 2.5\nset b to 1.25\nsay a + b\n",
            Opcode::AddNum,
            "ADD_NUM",
            "3.75",
        ),
    ] {
        let mut chunk = compile(source);
        replace_first_add(&mut chunk, opcode);
        let bytes = chunk.encode();
        let decoded = Chunk::decode(&bytes).expect("the specialized opcode must decode");
        assert_eq!(decoded, chunk);
        assert!(
            disassemble(&decoded).contains(mnemonic),
            "the disassembly must name {mnemonic}:\n{}",
            disassemble(&decoded)
        );

        let (mut vm, result) = run_chunk(&decoded);
        result.expect("the specialized opcode must run");
        assert_eq!(vm.take_output(), vec![expected.to_string()]);
        assert_eq!(vm.numeric_fast_path_hits(), 1);
        assert_eq!(vm.numeric_fast_path_fallbacks(), 0);
    }
}

#[test]
fn edge_add_int_falls_back_on_unicode_text_and_type_mismatch() {
    for opcode in [Opcode::AddInt, Opcode::AddNum] {
        let mut chunk = compile(
            "set a to \"héllo \"\n\
             set b to \"世界\"\n\
             say a + b\n",
        );
        replace_first_add(&mut chunk, opcode);
        let decoded = Chunk::decode(&chunk.encode()).expect("chunk must decode");
        let (mut vm, result) = run_chunk(&decoded);
        result.unwrap_or_else(|error| panic!("{opcode:?} must fall back to text +: {error}"));

        assert_eq!(vm.take_output(), vec!["héllo 世界".to_string()]);
        assert_eq!(vm.numeric_fast_path_hits(), 0);
        assert_eq!(vm.numeric_fast_path_fallbacks(), 1);
    }
}

#[test]
fn edge_add_num_on_mixed_types_preserves_the_runtime_error() {
    for opcode in [Opcode::AddInt, Opcode::AddNum] {
        let mut chunk = compile("set a to \"x\"\nset b to 1\nsay a + b\n");
        replace_first_add(&mut chunk, opcode);
        let (vm, result) = run_chunk(&chunk);

        let error = result.expect_err("text + number must still fail");
        assert!(
            matches!(error, Error::Runtime(_, _)),
            "the failure kind must stay Runtime: {error:?}"
        );
        assert_eq!(error.message(), "Cannot add non-numbers");
        assert_eq!(vm.numeric_fast_path_fallbacks(), 1);
    }
}

#[test]
fn edge_specialized_opcode_with_empty_stack_is_a_clean_error() {
    for opcode in [Opcode::AddInt, Opcode::AddNum] {
        let mut chunk = compile("set a to 1\n");
        chunk.main.code = vec![Instruction {
            opcode,
            arg: 0,
            aux: 0,
            line: 1,
            column: 1,
        }];
        let (_, result) = run_chunk(&chunk);

        let error = result.expect_err("a specialized ADD with no operands must fail");
        assert!(
            matches!(error, Error::Runtime(_, _)),
            "the failure kind must stay Runtime: {error:?}"
        );
        assert_eq!(
            error.message(),
            "bytecode left the operand stack empty where a value was needed"
        );
    }
}

#[test]
fn edge_specialized_fast_path_still_charges_the_step_budget() {
    let source = "set total to 0\n\
         set value to 1\n\
         repeat 1000 times\n\
             set total to total + value\n\
         end\n\
         total\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_max_steps(80);
    vm.set_echo(false);

    let error = vm
        .run(&chunk)
        .expect_err("the step budget must stop the loop even on the fast path");
    assert!(
        matches!(error, Error::Limit(..)),
        "the failure kind must stay Limit: {error:?}"
    );
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "the fast path must have run before the budget ran out"
    );
}

#[test]
fn edge_add_inside_an_if_in_a_numeric_loop_specializes() {
    let source = "set total to 0\n\
         repeat 100 times\n\
             if total is greater than -1 then\n\
                 set total to total + 2\n\
             end\n\
         end\n\
         say total\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["200".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "an ADD guarded by an if inside a numeric loop must specialize: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
}

#[test]
fn edge_add_in_a_catch_block_inside_a_loop_specializes() {
    let source = "set total to 0\n\
         repeat 30 times\n\
             try\n\
                 set bad to 1 + \"one\"\n\
             catch error\n\
                 set total to total + 1\n\
             end\n\
         end\n\
         say total\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["30".to_string()]);
    assert_eq!(
        vm.numeric_fast_path_hits(),
        22,
        "the catch block's ADD must share loop feedback across its frames: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
    assert_eq!(vm.numeric_fast_path_fallbacks(), 0);
}

#[test]
fn edge_repeated_function_calls_share_loop_specialization_feedback() {
    let source = "to sum_to(n)\n\
             set total to 0\n\
             for each i from 1 to n\n\
                 set total to total + i\n\
             end\n\
             give back total\n\
         end\n\
         say sum_to(20)\n\
         say sum_to(20)\n";
    let mut vm = run(source);

    assert_eq!(vm.take_output(), vec!["210".to_string(), "210".to_string()]);
    assert_eq!(
        vm.numeric_fast_path_hits(),
        32,
        "a repeated call must reuse the block's learned specialization: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
    assert_eq!(vm.numeric_fast_path_fallbacks(), 0);
}
