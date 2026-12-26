//! Phase 209: expanded SSA IR and native JIT for unboxed floats, direct-call
//! inlining, and OSR/deopt safety.

use redblue::bytecode::ir::{
    verify_function, IrBlock, IrFunction, IrInstruction, IrOp, IrPhi, IrTerminator,
};
use redblue::bytecode::jit::{
    compile_chunk_with_backend, compile_function, compile_function_with_backend, BackendKind,
    JitError, MAX_NATIVE_BOXES,
};
use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{Chunk, Constant, Opcode};
use redblue::lexer::Lexer;
use redblue::parser;
use redblue::{compile_source, run_isolated, Error, Value, ValueKind};

fn compile(source: &str) -> Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn backends() -> Vec<BackendKind> {
    let mut backends = vec![BackendKind::Portable];
    if BackendKind::native_supported() {
        backends.insert(0, BackendKind::X86_64Native);
    }
    backends
}

fn bytecode_run(source: &str) -> (Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    (result, vm.take_output())
}

fn interpreter_run(source: &str) -> (Result<Value, Error>, Vec<String>) {
    let tokens = Lexer::tokenize(source).unwrap_or_else(|error| panic!("lex failed: {error}"));
    let program = parser::parse(tokens).unwrap_or_else(|error| panic!("parse failed: {error}"));
    let (mut vm, result) = run_isolated(&program);
    (result, vm.take_output())
}

fn assert_hand_built_float_loop_matches_bytecode(
    function: &IrFunction,
    constants: &[Constant],
    expected_source: &str,
) {
    let (bytecode_result, bytecode_output) = bytecode_run(expected_source);
    let bytecode_value = bytecode_result
        .unwrap_or_else(|error| panic!("hand-built loop reference bytecode must succeed: {error}"));
    for backend in backends() {
        let program = compile_function_with_backend(function, constants, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} long loop must not fail: {error}"));
        assert_eq!(
            output.value, bytecode_value,
            "{backend:?} value must match bytecode"
        );
        assert_eq!(
            output.output, bytecode_output,
            "{backend:?} output must match bytecode"
        );
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} loop must exercise unboxed floats: {:?}",
            output.stats
        );
    }
}

#[test]
fn float_loop_uses_unboxed_f64_fast_path_on_both_backends() {
    let source = "set x to 0.1\n\
         set i to 0\n\
         while i is less than 10\n\
             set x to x + 0.3\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let (interpreter_result, interpreter_output) = interpreter_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert!(
        interpreter_result.is_ok(),
        "interpreter must run: {interpreter_result:?}"
    );
    assert_eq!(bytecode_output, interpreter_output);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} must execute the unboxed f64 fast path: {:?}",
            output.stats
        );
        assert_eq!(
            output.stats.overflow_fallbacks, 0,
            "{backend:?} float arithmetic must not overflow ints"
        );
        if backend == BackendKind::X86_64Native {
            assert!(!program.machine_code().is_empty());
        }
    }
}

#[test]
fn mixed_int_float_loop_matches_bytecode_and_hits_float_path() {
    let source = "set x to 0.5\n\
         set i to 0\n\
         while i is less than 6\n\
             set x to i + x\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(
            output.stats.float_fast_path_hits >= 6,
            "{backend:?} float hits: {:?}",
            output.stats
        );
    }
}

#[test]
fn direct_call_loop_inlines_and_matches_bytecode() {
    let source = "to add_one(x)\n\
             give back x + 1\n\
         end\n\
         set total to 0\n\
         set i to 0\n\
         while i is less than 5000\n\
             set total to add_one(total)\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["5000".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(
            output.stats.int_fast_path_hits > 0,
            "{backend:?} int hits: {:?}",
            output.stats
        );
        if backend == BackendKind::X86_64Native {
            assert!(!program.machine_code().is_empty());
        }
    }
}

#[test]
fn edge_float_loop_non_finite_arithmetic_reports_runtime_error() {
    let source = "set x to 1.1\n\
         set i to 0\n\
         while i is less than 1100\n\
             set x to x * 2\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error = bytecode_result.expect_err("bytecode must reject infinity");
    assert_eq!(bytecode_error.message(), "infinity is not a finite number");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .run(&[])
            .expect_err("non-finite float arithmetic must fail instead of producing infinity");
        match &error {
            JitError::Runtime(inner) => {
                assert!(
                    matches!(inner, Error::Runtime(_, _)),
                    "{backend:?}: {inner:?}"
                );
                assert_eq!(inner.label(), "RuntimeError");
                assert_eq!(inner.message(), "infinity is not a finite number");
                assert_eq!(
                    inner.span(),
                    bytecode_error.span(),
                    "{backend:?} span parity"
                );
            }
            other => panic!("{backend:?} must surface a runtime error, got {other:?}"),
        }
        assert_eq!(error.label(), "RuntimeError");
    }
}

#[test]
fn edge_impure_callee_is_refused_before_native_emission() {
    let source = "to noisy(x)\n\
             say x\n\
             give back x\n\
         end\n\
         say noisy(1)\n";
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => panic!("a call to an impure function must be refused by {backend:?}"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("not a pure inlineable function"),
                    "{message}"
                );
            }
            other => panic!("expected UnsupportedOperation, got {other:?}"),
        }
    }
}

#[test]
fn edge_osr_float_loop_completes_without_bailout() {
    let source = "set x to 0.1\n\
         set i to 0\n\
         while i is less than 8\n\
             set x to x + 0.3\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let chunk = compile(source);
    let mut baseline = BytecodeVm::new();
    baseline.set_echo(false);
    baseline
        .run(&chunk)
        .unwrap_or_else(|error| panic!("baseline must run: {error}"));
    let baseline_output = baseline.take_output();
    let mut osr = BytecodeVm::with_hot_loop_threshold(2);
    osr.set_echo(false);
    osr.set_osr_enabled(true);
    osr.run(&chunk)
        .unwrap_or_else(|error| panic!("OSR run must succeed: {error}"));
    assert_eq!(osr.take_output(), baseline_output);
    if BackendKind::native_supported() {
        assert!(osr.osr_entries() >= 1, "the hot float loop must enter OSR");
        assert_eq!(osr.osr_bailouts(), 0, "pure float loop must not bail out");
        assert!(
            osr.osr_completions() >= 1,
            "native OSR must complete the block"
        );
    }
}

#[test]
fn edge_direct_call_value_observation_is_refused() {
    let source = "to add_one(x)\n\
             give back x + 1\n\
         end\n\
         set f to add_one\n\
         say 0\n";
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => panic!("observing a function value must be refused by {backend:?}"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("observed as a value"),
                    "{backend:?}: {message}"
                );
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_direct_call_parameter_return_inlines_copy() {
    let source = "to identity(x)\n\
             give back x\n\
         end\n\
         say identity(41)\n\
         give back identity(7)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(bytecode_output, vec!["41".to_string()]);
    assert_eq!(bytecode_value, Value::Number(7.0));
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value, bytecode_value,
            "{backend:?} parameter-return value parity"
        );
        if backend == BackendKind::X86_64Native {
            assert!(!program.machine_code().is_empty());
        }
    }
}

#[test]
fn edge_direct_call_unary_callee_inlines_neg_and_not() {
    let source = "to negate(x)\n\
             give back -x\n\
         end\n\
         to invert(flag)\n\
             give back not flag\n\
         end\n\
         say negate(5)\n\
         say invert(yes)\n\
         give back negate(-3)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(bytecode_output, vec!["-5".to_string(), "no".to_string()]);
    assert_eq!(bytecode_value, Value::Number(3.0));
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value, bytecode_value,
            "{backend:?} unary-inlining value parity"
        );
    }
}

#[test]
fn edge_forward_direct_call_is_refused_before_declaration() {
    let source = "say later(1)\n\
         to later(x)\n\
             give back x + 1\n\
         end\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error =
        bytecode_result.expect_err("bytecode must not bind the callee before its declaration runs");
    assert_eq!(bytecode_error.label(), "RuntimeError");
    assert_eq!(
        bytecode_error.message(),
        "Unknown function 'later'",
        "bytecode must report the unbound callee"
    );
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => panic!("a forward direct call must be refused by {backend:?}"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("not dominated by the declaration"),
                    "{backend:?}: {message}"
                );
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_call_not_dominated_by_conditional_declaration_is_refused() {
    let source = "set flag to no\n\
         if flag then\n\
             to hidden(x)\n\
                 give back x + 1\n\
             end\n\
         end\n\
         say hidden(1)\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error =
        bytecode_result.expect_err("an untaken declaration must leave the callee unbound");
    assert_eq!(bytecode_error.label(), "RuntimeError");
    assert_eq!(
        bytecode_error.message(),
        "Unknown function 'hidden'",
        "bytecode must report the unbound callee"
    );
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => {
                panic!("a call not dominated by its declaration must be refused by {backend:?}")
            }
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("not dominated by the declaration"),
                    "{backend:?}: {message}"
                );
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_public_compile_function_rejects_uninlined_call() {
    let constants = vec![Constant::Text("helper".to_string())];
    let function = IrFunction {
        name: "main".to_string(),
        value_count: 1,
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![IrInstruction {
                offset: 0,
                result: Some(0),
                op: IrOp::Call {
                    name: 0,
                    args: Vec::new(),
                },
            }],
            terminator: IrTerminator::Return(Some(0)),
        }],
    };
    verify_function(&function).expect("retained Call IR must still verify");
    let expected = "lower through compile_block/compile_chunk for call inlining";
    for backend in backends() {
        let error = match compile_function_with_backend(&function, &constants, backend) {
            Ok(_) => panic!("{backend:?} must reject an uninlined Call"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(message.contains(expected), "{backend:?}: {message}");
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
    let error = match compile_function(&function, &constants) {
        Ok(_) => panic!("default compile_function must reject an uninlined Call"),
        Err(error) => error,
    };
    match error {
        JitError::UnsupportedOperation(message) => {
            assert!(message.contains(expected), "{message}");
        }
        other => panic!("expected UnsupportedOperation from default backend, got {other:?}"),
    }
}

#[test]
fn edge_multi_block_callee_is_refused_for_inlining() {
    let source = "to clamp_positive(x)\n\
             if x is less than 0 then\n\
                 give back 0\n\
             end\n\
             give back x\n\
         end\n\
         say clamp_positive(3)\n";
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => panic!("a branching callee must be refused by {backend:?}"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("not a pure inlineable function"),
                    "{backend:?}: {message}"
                );
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_negative_fractional_float_loop_matches_bytecode() {
    let source = "set x to -0.75\n\
         set i to 0\n\
         while i is less than 5\n\
             set x to x - 0.25\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} negative float loop must use the f64 fast path: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_zero_iteration_float_loop_has_no_float_fast_path_hits() {
    let source = "set x to 0.5\n\
         set i to 0\n\
         while i is less than 0\n\
             set x to x + 0.25\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["0.5".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.stats.float_fast_path_hits, 0,
            "{backend:?} must not execute the loop body: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_float_loop_integer_results_match_bytecode() {
    // 0.5 -> 1.0 -> 1.5 -> 2.0: the odd turns produce an integral float that
    // the inline path re-encodes as an exact safe integer.
    let source = "set x to 0.5\n\
         set i to 0\n\
         while i is less than 3\n\
             set x to x + 0.5\n\
             set i to i + 1\n\
         end\n\
         say x\n\
         give back x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["2".to_string()]);
    let bytecode_value = bytecode_result
        .as_ref()
        .expect("bytecode result was checked above")
        .clone();
    assert_eq!(bytecode_value, Value::Number(2.0));
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value, bytecode_value,
            "{backend:?} exact integer-result value parity"
        );
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} mixed integer/float loop must use the fast path: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_float_loop_negative_zero_preserves_sign() {
    // -0.5 * 0.0 is -0.0, which the inline safe-integer encoding must not
    // collapse to positive zero.
    let source = "set x to -0.5\n\
         set i to 0\n\
         while i is less than 2\n\
             set x to x * 0.0\n\
             set i to i + 1\n\
         end\n\
         give back x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    let ValueKind::Number(bytecode_number) = bytecode_value.kind() else {
        panic!("bytecode reference must answer with a number: {bytecode_value:?}");
    };
    assert!(
        bytecode_number.is_sign_negative(),
        "bytecode reference must be negative zero: {bytecode_number:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value, bytecode_value,
            "{backend:?} negative-zero value parity"
        );
        let ValueKind::Number(number) = output.value.kind() else {
            panic!("{backend:?} must answer with a number: {:?}", output.value);
        };
        assert!(
            number.is_sign_negative(),
            "{backend:?} must preserve the -0.0 sign bit"
        );
        assert_eq!(
            number.to_bits(),
            bytecode_number.to_bits(),
            "{backend:?} negative-zero bit parity"
        );
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} negative-zero products must use the float path: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_long_int_loop_exceeds_native_box_budget_without_exhausting_it() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i < 70000\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["2449965000".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program.run(&[]).unwrap_or_else(|error| {
            panic!("{backend:?} long int loop must not exhaust the box budget: {error}")
        });
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(
            output.stats.int_fast_path_hits > 0,
            "{backend:?} long int loop must use the int fast path: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_long_inlined_call_loop_exceeds_native_box_budget_without_exhausting_it() {
    let source = "to add_one(x)\n\
             give back x + 1\n\
         end\n\
         set total to 0\n\
         set i to 0\n\
         while i < 70000\n\
             set total to add_one(total)\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["70000".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program.run(&[]).unwrap_or_else(|error| {
            panic!("{backend:?} long inlined call loop must not exhaust the box budget: {error}")
        });
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
    }
}

#[test]
fn edge_osr_direct_call_loop_inlines_and_completes_natively() {
    let source = "to add_one(x)\n\
             give back x + 1\n\
         end\n\
         set total to 0\n\
         set i to 0\n\
         while i is less than 200\n\
             set total to add_one(total)\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let chunk = compile(source);
    let mut baseline = BytecodeVm::new();
    baseline.set_echo(false);
    baseline
        .run(&chunk)
        .unwrap_or_else(|error| panic!("baseline must run: {error}"));
    let baseline_output = baseline.take_output();
    assert_eq!(baseline_output, vec!["200".to_string()]);
    let mut osr = BytecodeVm::with_hot_loop_threshold(2);
    osr.set_echo(false);
    osr.set_osr_enabled(true);
    osr.run(&chunk)
        .unwrap_or_else(|error| panic!("OSR direct-call run must succeed: {error}"));
    assert_eq!(osr.take_output(), baseline_output);
    if BackendKind::native_supported() {
        assert!(
            osr.osr_entries() >= 1,
            "the hot direct-call loop must enter OSR"
        );
        assert_eq!(
            osr.osr_bailouts(),
            0,
            "inlined direct call must not bail out"
        );
        assert!(
            osr.osr_completions() >= 1,
            "native OSR must complete the direct-call block"
        );
    }
}

#[test]
fn edge_long_float_loop_exceeds_native_box_budget_without_exhausting_it() {
    let source = "set x to 0.1\n\
         set i to 0\n\
         while i < 70000\n\
             set x to x + 0.3\n\
             set i to i + 1\n\
         end\n\
         say x\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program.run(&[]).unwrap_or_else(|error| {
            panic!("{backend:?} long float loop must recycle float slots: {error}")
        });
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} long float loop must use the unboxed f64 path: {:?}",
            output.stats
        );
    }
}

#[test]
fn edge_loop_header_roots_preheader_ssa_float_across_recycling() {
    // Value 2 is a dynamic 0.75 float defined before the loop and kept alive
    // only through SSA liveness (not a variable binding or constant). The body
    // allocates a different dynamic float (0.25 + 0.25 = 0.5) every iteration,
    // so crossing 65,536 iterations recycles float slots while value 2 must
    // remain rooted. Without it, the recycled slot is overwritten and the
    // result becomes 0.5 instead of 0.75.
    let constants = vec![
        Constant::Number(0.5),
        Constant::Number(0.25),
        Constant::Number(0.0),
        Constant::Number(70_000.0),
        Constant::Number(1.0),
    ];
    let function = IrFunction {
        name: "main".to_string(),
        value_count: 10,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![
                    IrInstruction {
                        offset: 0,
                        result: Some(0),
                        op: IrOp::Const(0),
                    },
                    IrInstruction {
                        offset: 1,
                        result: Some(1),
                        op: IrOp::Const(1),
                    },
                    IrInstruction {
                        offset: 2,
                        result: Some(2),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 0,
                            right: 1,
                        },
                    },
                    IrInstruction {
                        offset: 3,
                        result: Some(3),
                        op: IrOp::Const(2),
                    },
                    IrInstruction {
                        offset: 4,
                        result: Some(4),
                        op: IrOp::Const(3),
                    },
                    IrInstruction {
                        offset: 5,
                        result: Some(5),
                        op: IrOp::Const(4),
                    },
                ],
                terminator: IrTerminator::Jump(1),
            },
            IrBlock {
                id: 1,
                offset: 6,
                stack_depth: 1,
                phis: vec![IrPhi {
                    result: 6,
                    inputs: vec![(0, 3), (2, 9)],
                }],
                instructions: vec![IrInstruction {
                    offset: 6,
                    result: Some(7),
                    op: IrOp::Binary {
                        opcode: Opcode::Less,
                        left: 6,
                        right: 4,
                    },
                }],
                terminator: IrTerminator::Branch {
                    condition: 7,
                    if_true: 2,
                    if_false: 3,
                },
            },
            IrBlock {
                id: 2,
                offset: 7,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![
                    IrInstruction {
                        offset: 7,
                        result: Some(8),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 1,
                            right: 1,
                        },
                    },
                    IrInstruction {
                        offset: 8,
                        result: Some(9),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 6,
                            right: 5,
                        },
                    },
                ],
                terminator: IrTerminator::Jump(1),
            },
            IrBlock {
                id: 3,
                offset: 9,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: IrTerminator::Return(Some(2)),
            },
        ],
    };
    assert_hand_built_float_loop_matches_bytecode(
        &function,
        &constants,
        "set x to 0.5 + 0.25\n\
         set i to 0\n\
         while i < 70000\n\
             set scratch to 0.25 + 0.25\n\
             set i to i + 1\n\
         end\n\
         give back x\n",
    );
}

#[test]
fn edge_loop_header_roots_phi_float_result_across_recycling() {
    // Phi result 6 carries a dynamic 0.75 float across the back edge and is
    // returned after the loop. It is not a variable binding or constant and is
    // a def of the header block, so only explicit phi-result rooting keeps it
    // alive. The body computes a different dynamic float (0.5) first, which
    // would overwrite the recycled phi slot; the loop must still return 0.75.
    let constants = vec![
        Constant::Number(0.5),
        Constant::Number(0.25),
        Constant::Number(0.0),
        Constant::Number(70_000.0),
        Constant::Number(1.0),
    ];
    let function = IrFunction {
        name: "main".to_string(),
        value_count: 11,
        blocks: vec![
            IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![
                    IrInstruction {
                        offset: 0,
                        result: Some(0),
                        op: IrOp::Const(0),
                    },
                    IrInstruction {
                        offset: 1,
                        result: Some(1),
                        op: IrOp::Const(1),
                    },
                    IrInstruction {
                        offset: 2,
                        result: Some(2),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 0,
                            right: 1,
                        },
                    },
                    IrInstruction {
                        offset: 3,
                        result: Some(3),
                        op: IrOp::Const(2),
                    },
                    IrInstruction {
                        offset: 4,
                        result: Some(4),
                        op: IrOp::Const(3),
                    },
                    IrInstruction {
                        offset: 5,
                        result: Some(5),
                        op: IrOp::Const(4),
                    },
                ],
                terminator: IrTerminator::Jump(1),
            },
            IrBlock {
                id: 1,
                offset: 6,
                stack_depth: 2,
                phis: vec![
                    IrPhi {
                        result: 6,
                        inputs: vec![(0, 2), (2, 6)],
                    },
                    IrPhi {
                        result: 7,
                        inputs: vec![(0, 3), (2, 10)],
                    },
                ],
                instructions: vec![IrInstruction {
                    offset: 6,
                    result: Some(8),
                    op: IrOp::Binary {
                        opcode: Opcode::Less,
                        left: 7,
                        right: 4,
                    },
                }],
                terminator: IrTerminator::Branch {
                    condition: 8,
                    if_true: 2,
                    if_false: 3,
                },
            },
            IrBlock {
                id: 2,
                offset: 7,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![
                    IrInstruction {
                        offset: 7,
                        result: Some(9),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 1,
                            right: 1,
                        },
                    },
                    IrInstruction {
                        offset: 8,
                        result: Some(10),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 7,
                            right: 5,
                        },
                    },
                ],
                terminator: IrTerminator::Jump(1),
            },
            IrBlock {
                id: 3,
                offset: 9,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: IrTerminator::Return(Some(6)),
            },
        ],
    };
    assert_hand_built_float_loop_matches_bytecode(
        &function,
        &constants,
        "set x to 0.5 + 0.25\n\
         set i to 0\n\
         while i < 70000\n\
             set scratch to 0.25 + 0.25\n\
             set i to i + 1\n\
         end\n\
         give back x\n",
    );
}

#[test]
fn edge_inlined_callee_runtime_error_reports_callee_span() {
    let source = "to add_one(x)\n\
         give back x + 1\n\
     end\n\
     say add_one(\"a\")\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error = bytecode_result.expect_err("bytecode must reject text + number");
    assert_eq!(
        bytecode_error.span().map(|span| span.line),
        Some(2),
        "bytecode error must point at the callee body line"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .run(&[])
            .expect_err("type mismatch inside the inlined callee must fail");
        match &error {
            JitError::Runtime(inner) => {
                assert!(
                    matches!(inner, Error::Runtime(_, _)),
                    "{backend:?}: {inner:?}"
                );
                assert_eq!(inner.label(), bytecode_error.label());
                assert_eq!(inner.message(), bytecode_error.message());
                assert_eq!(
                    inner.span(),
                    bytecode_error.span(),
                    "{backend:?} inlined callee span parity"
                );
            }
            other => panic!("{backend:?} must surface a runtime error, got {other:?}"),
        }
        assert_eq!(error.label(), bytecode_error.label());
    }
}

#[test]
fn edge_direct_call_two_args_multi_instruction_callee() {
    let source = "to combine(a, b)\n\
         give back b * 10 + a\n\
     end\n\
     say combine(3, 4)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["43".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
    }
}

#[test]
fn edge_direct_call_zero_arg_callee_matches_bytecode() {
    let source = "to answer()\n\
         give back 40 + 2\n\
     end\n\
     say answer()\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    assert_eq!(bytecode_output, vec!["42".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
    }
}

#[test]
fn edge_float_slot_limit_reports_float_limit_not_box_limit() {
    // Fill every unboxed-float slot with pinned number constants, then force
    // one more distinct non-integer result. The failure must blame the float
    // slot table, not the unrelated heap-box table.
    let mut constants = vec![Constant::Number(0.5); MAX_NATIVE_BOXES];
    constants[0] = Constant::Number(1.1);
    let function = IrFunction {
        name: "main".to_string(),
        value_count: 3,
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![
                IrInstruction {
                    offset: 0,
                    result: Some(0),
                    op: IrOp::Const(0),
                },
                IrInstruction {
                    offset: 1,
                    result: Some(1),
                    op: IrOp::Const(1),
                },
                IrInstruction {
                    offset: 2,
                    result: Some(2),
                    op: IrOp::Binary {
                        opcode: Opcode::Add,
                        left: 0,
                        right: 1,
                    },
                },
            ],
            terminator: IrTerminator::Return(Some(2)),
        }],
    };
    let expected = format!("Native float-slot limit of {MAX_NATIVE_BOXES} reached");
    for backend in backends() {
        let program = compile_function_with_backend(&function, &constants, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .run(&[])
            .expect_err("an exhausted float-slot table must fail cleanly");
        match &error {
            JitError::Runtime(inner) => {
                assert!(matches!(inner, Error::Limit(_, _)), "{inner:?}");
                assert_eq!(inner.label(), "RuntimeError");
                assert_eq!(inner.message(), expected);
            }
            other => panic!("{backend:?} must surface a float-slot limit, got {other:?}"),
        }
        assert_eq!(error.label(), "RuntimeError");
        assert!(error.is_resource_limit());
        assert_eq!(error.message(), expected);
    }
}

#[test]
fn edge_direct_call_arity_mismatch_is_refused() {
    let source = "to add_one(x)\n\
         give back x + 1\n\
     end\n\
     say add_one(1, 2)\n";
    let chunk = compile(source);
    for backend in backends() {
        let result = compile_chunk_with_backend(&chunk, backend);
        assert!(
            result.is_err(),
            "an arity-mismatched direct call must be refused by {backend:?}"
        );
        let error = match result {
            Ok(_) => panic!("arity mismatch must produce an error"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOperation(message) => {
                assert!(
                    message.contains("passes 2 argument(s), expected 1"),
                    "{backend:?}: {message}"
                );
            }
            other => panic!("expected UnsupportedOperation from {backend:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_unused_direct_function_declaration_is_pruned_safely() {
    let source = "to unused(x)\n\
         give back x + 1\n\
     end\n\
     say 7\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
    }
}

#[test]
fn edge_direct_call_mixed_float_callee_matches_bytecode() {
    let source = "to mix(a, b)\n\
         give back a * 1.5 + b\n\
     end\n\
     set total to 0.0\n\
     set i to 0\n\
     while i is less than 20\n\
         set total to mix(total, 0.25)\n\
         set i to i + 1\n\
     end\n\
     say total\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
    }
}
