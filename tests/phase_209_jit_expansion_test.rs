//! Phase 209: expanded SSA IR and native JIT for unboxed floats, direct-call
//! inlining, and OSR/deopt safety.

use redblue::bytecode::jit::{compile_chunk_with_backend, BackendKind, JitError};
use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::Chunk;
use redblue::lexer::Lexer;
use redblue::parser;
use redblue::{compile_source, run_isolated, Error, Value};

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
    assert!(bytecode_result.is_ok(), "bytecode must run: {bytecode_result:?}");
    assert!(interpreter_result.is_ok(), "interpreter must run: {interpreter_result:?}");
    assert_eq!(bytecode_output, interpreter_output);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_result.as_ref().unwrap().clone(), "{backend:?} value parity");
        assert!(
            output.stats.float_fast_path_hits > 0,
            "{backend:?} must execute the unboxed f64 fast path: {:?}",
            output.stats
        );
        assert_eq!(output.stats.overflow_fallbacks, 0, "{backend:?} float arithmetic must not overflow ints");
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
    assert!(bytecode_result.is_ok(), "bytecode must run: {bytecode_result:?}");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(output.stats.float_fast_path_hits >= 6, "{backend:?} float hits: {:?}", output.stats);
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
    assert!(bytecode_result.is_ok(), "bytecode must run: {bytecode_result:?}");
    assert_eq!(bytecode_output, vec!["5000".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert!(output.stats.int_fast_path_hits > 0, "{backend:?} int hits: {:?}", output.stats);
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
                assert!(matches!(inner, Error::Runtime(_, _)), "{backend:?}: {inner:?}");
                assert_eq!(inner.label(), "RuntimeError");
                assert_eq!(inner.message(), "infinity is not a finite number");
                assert_eq!(inner.span(), bytecode_error.span(), "{backend:?} span parity");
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
                assert!(message.contains("not a pure inlineable function"), "{message}");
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
    osr.run(&chunk).unwrap_or_else(|error| panic!("OSR run must succeed: {error}"));
    assert_eq!(osr.take_output(), baseline_output);
    if BackendKind::native_supported() {
        assert!(osr.osr_entries() >= 1, "the hot float loop must enter OSR");
        assert_eq!(osr.osr_bailouts(), 0, "pure float loop must not bail out");
        assert!(osr.osr_completions() >= 1, "native OSR must complete the block");
    }
}
