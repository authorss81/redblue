//! Phase 192: native machine-code backend over verified SSA IR.
//!
//! The native path must agree with the tree-walking interpreter and the
//! bytecode VM on every differential program, must keep runtime errors and
//! guarded traps intact, and must refuse malformed IR or unsupported opcodes
//! before any executable page is mapped.

use redblue::bytecode::ir::{
    lower_block, verify_function, IrBlock, IrFunction, IrInstruction, IrOp, IrPhi, IrTerminator,
};
use redblue::bytecode::jit::{
    compile_chunk, compile_chunk_with_backend, compile_function_with_backend, BackendKind,
    JitError, NativeProgram, NativeSession, NativeStats, TrapKind, MAX_NATIVE_INSTRUCTIONS,
};
use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{Chunk, Constant, Opcode};
use redblue::lexer::Lexer;
use redblue::parser;
use redblue::{compile_source, run_isolated, Error, Value, ValueKind};

fn compile(source: &str) -> Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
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

type BackendRun = Result<(Value, Vec<String>, NativeStats), JitError>;
type BackendResult = (BackendKind, BackendRun);

fn compile_backends() -> Vec<BackendKind> {
    let mut backends = vec![BackendKind::Portable];
    if BackendKind::native_supported() {
        backends.insert(0, BackendKind::X86_64Native);
    }
    backends
}

fn all_backends(source: &str) -> Vec<BackendResult> {
    let chunk = compile(source);
    let function = lower_block(&chunk.main, &chunk.constants)
        .unwrap_or_else(|error| panic!("lowering failed: {error}"));
    verify_function(&function).unwrap_or_else(|error| panic!("verification failed: {error}"));
    compile_backends()
        .into_iter()
        .map(|backend| {
            let program = compile_chunk_with_backend(&chunk, backend)
                .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
            let result = program
                .run(&[])
                .map(|output| (output.value, output.output, output.stats));
            (backend, result)
        })
        .collect()
}

fn assert_differential(source: &str) -> NativeProgram {
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let (interpreter_result, interpreter_output) = interpreter_run(source);
    assert_eq!(
        bytecode_output, interpreter_output,
        "bytecode and tree-walker output must agree for {source:?}"
    );
    assert_eq!(
        bytecode_result.is_ok(),
        interpreter_result.is_ok(),
        "bytecode and tree-walker return status must agree for {source:?}"
    );

    let chunk = compile(source);
    let native =
        compile_chunk(&chunk).unwrap_or_else(|error| panic!("compile_chunk failed: {error}"));

    for (backend, result) in all_backends(source) {
        match result {
            Ok((value, output, _stats)) => {
                assert_eq!(
                    bytecode_output, output,
                    "{backend:?} output must equal bytecode output for {source:?}"
                );
                assert_eq!(
                    interpreter_output, output,
                    "{backend:?} output must equal interpreter output for {source:?}"
                );
                assert!(
                    bytecode_result.is_ok(),
                    "{backend:?} must return a value where bytecode does: {source:?}"
                );
                match bytecode_result.as_ref().map(|value| value.kind()) {
                    Ok(ValueKind::Number(_)) => {
                        assert!(matches!(value.kind(), ValueKind::Number(_)))
                    }
                    Ok(expected) => assert_eq!(
                        std::mem::discriminant(expected),
                        std::mem::discriminant(value.kind()),
                        "{backend:?} return value kind must agree with bytecode for {source:?}"
                    ),
                    Err(_) => unreachable!(),
                }
            }
            Err(error) => {
                let bytecode_error = match &bytecode_result {
                    Err(error) => error,
                    Ok(_) => {
                        panic!("{backend:?} failed although bytecode succeeded: {error}")
                    }
                };
                assert_eq!(
                    error.label(),
                    bytecode_error.label(),
                    "{backend:?} error label must match bytecode for {source:?}"
                );
                assert_eq!(
                    error.message(),
                    bytecode_error.message(),
                    "{backend:?} error message must match bytecode for {source:?}"
                );
                match &error {
                    JitError::Runtime(inner) => {
                        assert_eq!(
                            inner.span(),
                            bytecode_error.span(),
                            "{backend:?} error span must match bytecode for {source:?}"
                        );
                        assert_eq!(
                            inner.to_string(),
                            bytecode_error.to_string(),
                            "{backend:?} error display must match bytecode for {source:?}"
                        );
                    }
                    other => panic!(
                        "{backend:?} must surface a runtime error for {source:?}, got {other:?}"
                    ),
                }
            }
        }
    }
    native
}

#[test]
fn native_jit_matches_interpreter_and_bytecode_vm() {
    let source = "set i to 0\n\
         set total to 0\n\
         while i is less than 8\n\
             set total to total + i * 2\n\
             set i to i + 1\n\
         end\n\
         if total is 56 then\n\
             say \"ok\"\n\
         else\n\
             say \"bad\"\n\
         end\n\
         say total\n";
    let native = assert_differential(source);
    let output = native.run(&[]).expect("native program must run");
    assert_eq!(output.output, vec!["ok".to_string(), "56".to_string()]);
    if native.backend() == BackendKind::X86_64Native {
        assert!(!native.machine_code().is_empty());
        assert!(
            output.stats.int_fast_path_hits > 0,
            "the native integer fast path must have run: {:?}",
            output.stats
        );
        assert_eq!(output.stats.overflow_fallbacks, 0);
    } else {
        assert!(native.machine_code().is_empty());
    }
}

#[test]
fn edge_integer_overflow_falls_back_to_runtime_without_wrapping() {
    let source = "set big to 9007199254740992\n\
         set one to 1\n\
         set sum to big + one\n\
         set doubled to big * 2\n\
         set negative to 0 - big\n\
         set reduced to negative - one\n\
         set product to big * big\n\
         say sum\n\
         say doubled\n\
         say negative\n\
         say reduced\n\
         say product\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert!(
        bytecode_result.is_ok(),
        "bytecode must run: {bytecode_result:?}"
    );
    let (interpreter_result, interpreter_output) = interpreter_run(source);
    assert!(
        interpreter_result.is_ok(),
        "interpreter must run: {interpreter_result:?}"
    );
    assert_eq!(bytecode_output, interpreter_output);

    for (backend, result) in all_backends(source) {
        let (value, output, stats) =
            result.unwrap_or_else(|error| panic!("{backend:?} must run without wrapping: {error}"));
        assert_eq!(
            output, bytecode_output,
            "{backend:?} overflow output must match"
        );
        assert!(matches!(value.kind(), ValueKind::Nothing));
        if backend == BackendKind::X86_64Native {
            assert!(
                stats.overflow_fallbacks >= 4,
                "overflow guards must fall back to shared runtime arithmetic: {stats:?}"
            );
        }
    }
}

#[test]
fn edge_recursion_depth_trap_is_a_clean_runtime_error() {
    let chunk = compile("say 1");
    let program = compile_chunk(&chunk).expect("simple program must compile");
    let session = NativeSession::with_max_call_depth(1);
    let guard = session
        .enter_call("outer")
        .expect("the first guarded call fits the limit");
    let trapped = program
        .run_in_session(&session, &[])
        .expect_err("a nested call beyond the depth limit must trap");
    match &trapped {
        JitError::Trap(TrapKind::RecursionDepthLimit { limit, .. }) => {
            assert_eq!(*limit, 1);
        }
        other => panic!("expected a recursion depth trap, got {other:?}"),
    }
    assert_eq!(trapped.label(), "RuntimeError");
    assert!(trapped.is_resource_limit());
    assert!(trapped.message().contains("Maximum call depth of 1"));
    assert_eq!(session.call_depth(), 1);
    drop(guard);
    assert_eq!(session.call_depth(), 0);
    program
        .run_in_session(&session, &[])
        .expect("the depth guard must be released after a trap");
}

#[test]
fn edge_invalid_ir_is_rejected_before_mapping_code() {
    let chunk = compile("say 1");
    let function = lower_block(&chunk.main, &chunk.constants).expect("valid lowering");
    verify_function(&function).expect("valid IR must verify");

    // Out-of-range constant: verify_function does not cover this, so the JIT's
    // own preparation must refuse it before native emission.
    let mut bad_constant = function.clone();
    let instruction = bad_constant
        .blocks
        .iter_mut()
        .flat_map(|block| block.instructions.iter_mut())
        .find(|instruction| matches!(instruction.op, IrOp::Const(_)))
        .expect("program must contain a constant load");
    instruction.op = IrOp::Const(77);
    for backend in compile_backends() {
        let error = match compile_function_with_backend(&bad_constant, &chunk.constants, backend) {
            Ok(_) => panic!("out-of-range constant must be refused by {backend:?}"),
            Err(error) => error,
        };
        assert!(matches!(error, JitError::InvalidIr(_)), "{error:?}");
        assert_eq!(error.label(), "InvalidIr");
    }

    // A tampered value id must trip verification itself.
    let mut bad_value = function.clone();
    let terminator = &mut bad_value.blocks[0].terminator;
    *terminator = IrTerminator::Return(Some(999));
    for backend in compile_backends() {
        let error = match compile_function_with_backend(&bad_value, &chunk.constants, backend) {
            Ok(_) => panic!("out-of-range SSA value must be refused by {backend:?}"),
            Err(error) => error,
        };
        assert!(matches!(error, JitError::InvalidIr(_)), "{error:?}");
    }

    // A block with no instructions or terminator values is still valid, but
    // a phi naming a non-predecessor must not compile.
    let mut bad_phi = function.clone();
    let block = IrBlock {
        id: 1,
        offset: 0,
        stack_depth: 1,
        phis: vec![IrPhi {
            result: function.value_count,
            inputs: vec![(9, 0)],
        }],
        instructions: Vec::new(),
        terminator: IrTerminator::Return(None),
    };
    bad_phi.blocks.push(block);
    bad_phi.value_count += 1;
    let first = &mut bad_phi.blocks[0];
    first.terminator = IrTerminator::Jump(1);
    assert!(matches!(
        verify_function(&bad_phi),
        Err(redblue::bytecode::ir::LowerError::Verification(_))
    ));
    let error =
        match compile_function_with_backend(&bad_phi, &chunk.constants, BackendKind::Portable) {
            Ok(_) => panic!("malformed phi must be refused"),
            Err(error) => error,
        };
    assert!(matches!(error, JitError::InvalidIr(_)), "{error:?}");
}

#[test]
fn edge_unsupported_opcode_is_reported_without_execution() {
    let chunk = compile("set values to [1, 2, 3]\nsay values\n");
    let error = match compile_chunk(&chunk) {
        Ok(_) => panic!("list construction is not in the verified core IR"),
        Err(error) => error,
    };
    assert!(
        matches!(error, JitError::UnsupportedOpcode { .. }),
        "unsupported opcode must be named cleanly: {error:?}"
    );
    assert_eq!(error.label(), "UnsupportedOpcode");

    let call = lower_block(
        &redblue::bytecode::Block {
            name: "manual".to_string(),
            kind: redblue::bytecode::BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![redblue::bytecode::Instruction {
                opcode: Opcode::Call,
                arg: 0,
                aux: 0,
                line: 1,
            }],
            blocks: Vec::new(),
        },
        &[Constant::Nothing],
    )
    .expect_err("CALL is outside the lowered IR");
    assert!(matches!(
        call,
        redblue::bytecode::ir::LowerError::UnsupportedOpcode {
            opcode: Opcode::Call,
            ..
        }
    ));

    for opcode in [Opcode::AddInt, Opcode::AddNum] {
        let mut specialized = compile("set a to 1\nset b to 2\nsay a + b\n");
        let add = specialized
            .main
            .code
            .iter_mut()
            .find(|instruction| instruction.opcode == Opcode::Add)
            .expect("the program must contain an ADD to specialize");
        add.opcode = opcode;
        let error = match compile_chunk(&specialized) {
            Ok(_) => panic!("{opcode:?} must not silently use the generic ADD path"),
            Err(error) => error,
        };
        match error {
            JitError::UnsupportedOpcode {
                opcode: reported, ..
            } => assert_eq!(reported, opcode),
            other => panic!("expected UnsupportedOpcode for {opcode:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_runtime_errors_keep_message_and_label() {
    let source = "set bad to 1 / 0\nsay bad\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error = match bytecode_result {
        Ok(_) => panic!("division by zero must fail"),
        Err(error) => error,
    };
    assert_eq!(bytecode_error.label(), "RuntimeError");

    for (backend, result) in all_backends(source) {
        let error = match result {
            Ok(_) => panic!("{backend:?} must reject division by zero"),
            Err(error) => error,
        };
        match &error {
            JitError::Runtime(error) => {
                assert_eq!(error.label(), bytecode_error.label());
                assert_eq!(error.message(), bytecode_error.message());
            }
            other => panic!("{backend:?} must surface RuntimeError, got {other:?}"),
        }
        assert_eq!(error.label(), "RuntimeError");
    }
}

#[test]
fn edge_empty_and_negative_loop_programs_agree() {
    let empty = compile("");
    let native = compile_chunk(&empty).expect("empty main lowers to Return(None)");
    let output = native.run(&[]).expect("empty program must run");
    assert!(matches!(output.value.kind(), ValueKind::Nothing));
    assert!(output.output.is_empty());
    let (bytecode_result, bytecode_output) = bytecode_run("");
    assert!(bytecode_result.is_ok());
    assert!(bytecode_output.is_empty());

    let negative = "set i to -3\n\
         set total to 0\n\
         while i is less than 1\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let native = assert_differential(negative);
    let output = native.run(&[]).expect("negative loop must run");
    assert_eq!(output.output, vec!["-6".to_string()]);
}

#[test]
fn edge_session_depth_guard_resets_after_successful_runs() {
    let chunk = compile("say 42");
    let program = compile_chunk(&chunk).expect("simple program must compile");
    let session = NativeSession::with_max_call_depth(2);
    for _ in 0..5 {
        let output = program
            .run_in_session(&session, &[])
            .expect("sequential top-level runs must not accumulate depth");
        assert_eq!(output.output, vec!["42".to_string()]);
        assert_eq!(session.call_depth(), 0);
    }
}

#[test]
fn edge_type_mismatch_and_missing_variable_errors_are_preserved() {
    let source = "set bad to \"x\" - 1\nsay bad\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error = match bytecode_result {
        Ok(_) => panic!("bytecode must reject {source:?}"),
        Err(error) => error,
    };
    assert_eq!(bytecode_error.label(), "RuntimeError");
    for (backend, result) in all_backends(source) {
        let error = match result {
            Ok(_) => panic!("{backend:?} must reject {source:?}"),
            Err(error) => error,
        };
        match &error {
            JitError::Runtime(error) => {
                assert_eq!(error.label(), bytecode_error.label());
                assert_eq!(error.message(), bytecode_error.message());
            }
            other => panic!("{backend:?} must surface RuntimeError, got {other:?}"),
        }
    }

    // The analyzer refuses unknown names before either VM sees them, so build
    // an IR function that reads one directly and check the trampoline path.
    let function = IrFunction {
        name: "manual".to_string(),
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![IrInstruction {
                offset: 0,
                result: Some(0),
                op: IrOp::Load(0),
            }],
            terminator: IrTerminator::Return(Some(0)),
        }],
        value_count: 1,
    };
    let constants = vec![Constant::Text("missing".to_string())];
    for backend in compile_backends() {
        let program = compile_function_with_backend(&function, &constants, backend)
            .unwrap_or_else(|error| panic!("manual IR must compile for {backend:?}: {error}"));
        let error = match program.run(&[]) {
            Ok(_) => panic!("{backend:?} must reject an unbound variable"),
            Err(error) => error,
        };
        match &error {
            JitError::Runtime(error) => {
                assert_eq!(error.label(), "RuntimeError");
                assert_eq!(error.message(), "Unknown variable 'missing'");
            }
            other => panic!("{backend:?} must surface RuntimeError, got {other:?}"),
        }
    }
}

#[test]
fn edge_zero_loop_unicode_and_safe_integer_boundaries_agree() {
    let zero_loop = "set total to 0\n\
         while total is less than 0\n\
             set total to total + 1\n\
         end\n\
         say \"héllo 😀\"\n\
         say total\n";
    let native = assert_differential(zero_loop);
    let output = native.run(&[]).expect("zero-iteration loop must run");
    assert_eq!(output.output, vec!["héllo 😀".to_string(), "0".to_string()]);

    let boundaries = "set max to 9007199254740992\n\
         set min to 0 - max\n\
         set up to max + 0\n\
         set down to min - 0\n\
         set cancel to max + min\n\
         say up\n\
         say down\n\
         say cancel\n";
    let (bytecode_result, bytecode_output) = bytecode_run(boundaries);
    assert!(bytecode_result.is_ok());
    let (interpreter_result, interpreter_output) = interpreter_run(boundaries);
    assert!(interpreter_result.is_ok());
    assert_eq!(bytecode_output, interpreter_output);
    for (backend, result) in all_backends(boundaries) {
        let (_value, output, stats) = result.expect("boundary arithmetic must stay exact");
        assert_eq!(bytecode_output, output, "{backend:?} boundary output");
        if backend == BackendKind::X86_64Native {
            assert_eq!(
                stats.overflow_fallbacks, 0,
                "in-range safe integer arithmetic must not fall back: {stats:?}"
            );
            assert!(
                stats.int_fast_path_hits >= 4,
                "in-range safe integer arithmetic must use the fast path: {stats:?}"
            );
        }
    }
}

#[test]
fn edge_initial_bindings_use_slot_names_not_sorted_names() {
    let function = IrFunction {
        name: "bindings".to_string(),
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![
                IrInstruction {
                    offset: 0,
                    result: Some(0),
                    op: IrOp::Load(0),
                },
                IrInstruction {
                    offset: 1,
                    result: Some(1),
                    op: IrOp::Load(1),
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
                    result: None,
                    op: IrOp::Say(2),
                },
            ],
            terminator: IrTerminator::Return(None),
        }],
        value_count: 3,
    };
    let constants = vec![
        Constant::Text("zebra".to_string()),
        Constant::Text("alpha".to_string()),
    ];
    let env = vec![
        ("zebra".to_string(), Value::Number(20.0)),
        ("alpha".to_string(), Value::Number(22.0)),
    ];
    for backend in compile_backends() {
        let program =
            compile_function_with_backend(&function, &constants, backend).unwrap_or_else(|error| {
                panic!("manual binding IR must compile for {backend:?}: {error}")
            });
        let output = program
            .run(&env)
            .unwrap_or_else(|error| panic!("{backend:?} must run with initial bindings: {error}"));
        assert_eq!(output.output, vec!["42".to_string()]);
    }
}

#[test]
fn edge_runtime_error_spans_and_display_match_bytecode_vm() {
    for (source, expected_line) in [
        ("set a to 1\nset b to 2\nset bad to a / 0\nsay bad\n", 3),
        ("set a to \"x\"\nset bad to -a\nsay bad\n", 2),
    ] {
        let (bytecode_result, _) = bytecode_run(source);
        let bytecode_error = match bytecode_result {
            Ok(_) => panic!("bytecode must reject {source:?}"),
            Err(error) => error,
        };
        let expected_span = *bytecode_error
            .span()
            .expect("the bytecode failure must carry a source span");
        assert_eq!(expected_span.line, expected_line);
        for (backend, result) in all_backends(source) {
            let error = match result {
                Ok(_) => panic!("{backend:?} must reject {source:?}"),
                Err(error) => error,
            };
            match &error {
                JitError::Runtime(inner) => {
                    assert_eq!(inner.label(), bytecode_error.label());
                    assert_eq!(inner.message(), bytecode_error.message());
                    assert_eq!(
                        inner.span(),
                        Some(&expected_span),
                        "{backend:?} span must match the VM line/column"
                    );
                    assert_eq!(
                        inner.to_string(),
                        bytecode_error.to_string(),
                        "{backend:?} full error display must match the VM"
                    );
                }
                other => panic!("{backend:?} must surface RuntimeError, got {other:?}"),
            }
        }
    }
}

#[test]
fn edge_back_edge_step_budget_stops_runaway_loop() {
    let source = "set total to 0\n\
         while total is greater than -1\n\
             set total to total + 1\n\
         end\n\
         say total\n";
    let chunk = compile(source);
    lower_block(&chunk.main, &chunk.constants).expect("loop must lower");
    for backend in compile_backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"))
            .with_max_steps(64);
        assert_eq!(program.max_steps(), 64);
        let error = program
            .run(&[])
            .expect_err("a runaway loop must stop at the step budget");
        match &error {
            JitError::Runtime(inner) => {
                assert!(matches!(inner, Error::Limit(_, _)), "{inner:?}");
                assert_eq!(inner.label(), "RuntimeError");
                assert_eq!(
                    inner.message(),
                    "Step budget of 64 reached before the program finished"
                );
                assert_eq!(inner.span(), Some(&redblue::Span::new(2, 1)));
            }
            other => panic!("{backend:?} must surface a step limit, got {other:?}"),
        }
        assert_eq!(error.label(), "RuntimeError");
        assert!(error.is_resource_limit());
        assert_eq!(
            error.message(),
            "Step budget of 64 reached before the program finished"
        );
    }

    let finite = "set i to 0\n\
         set total to 0\n\
         while i is less than 3\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let native = assert_differential(finite);
    let output = native
        .run(&[])
        .expect("finite loop must stay within budget");
    assert_eq!(output.output, vec!["3".to_string()]);
}

#[test]
fn edge_native_backend_unsupported_platform_contract() {
    let chunk = compile("say 1");
    let function = lower_block(&chunk.main, &chunk.constants).expect("valid lowering");
    let explicit =
        compile_function_with_backend(&function, &chunk.constants, BackendKind::X86_64Native);
    let default = compile_function_with_backend(
        &function,
        &chunk.constants,
        if BackendKind::native_supported() {
            BackendKind::X86_64Native
        } else {
            BackendKind::Portable
        },
    )
    .expect("the target's default backend must compile");
    if BackendKind::native_supported() {
        let program = explicit.expect("native backend must compile where supported");
        assert_eq!(program.backend(), BackendKind::X86_64Native);
        assert!(!program.machine_code().is_empty());
        assert_eq!(default.backend(), BackendKind::X86_64Native);
    } else {
        let error = match explicit {
            Ok(_) => panic!("native backend must be refused on an unsupported target"),
            Err(error) => error,
        };
        assert!(
            matches!(error, JitError::UnsupportedPlatform(_)),
            "{error:?}"
        );
        assert_eq!(error.label(), "UnsupportedPlatform");
        assert_eq!(default.backend(), BackendKind::Portable);
    }
}

#[test]
fn edge_constant_declaration_reassignment_and_drop_parity() {
    let success = "constant TAU to 2\nsay TAU\n";
    let native = assert_differential(success);
    let output = native.run(&[]).expect("constant declaration must run");
    assert_eq!(output.output, vec!["2".to_string()]);

    for source in [
        "constant TAU to 2\nsay TAU\nset TAU to 3\nsay TAU\n",
        "constant A to 1\nconstant A to 2\nsay A\n",
    ] {
        let (bytecode_result, _) = bytecode_run(source);
        let bytecode_error = match bytecode_result {
            Ok(_) => panic!("bytecode must reject {source:?}"),
            Err(error) => error,
        };
        for (backend, result) in all_backends(source) {
            let error = match result {
                Ok(_) => panic!("{backend:?} must reject {source:?}"),
                Err(error) => error,
            };
            match &error {
                JitError::Runtime(inner) => {
                    assert_eq!(inner.label(), bytecode_error.label());
                    assert_eq!(inner.message(), bytecode_error.message());
                    assert_eq!(inner.span(), bytecode_error.span());
                    assert_eq!(inner.to_string(), bytecode_error.to_string());
                }
                other => panic!("{backend:?} must surface RuntimeError, got {other:?}"),
            }
            assert_eq!(error.label(), "RuntimeError");
        }
    }

    // Exercise `DropBinding` explicitly with a hand-built verified chunk. A
    // `DROP` releases a local binding; main's top-level `STORE` binds a global,
    // so the VM leaves it readable. Both native backends must agree on the
    // resulting output (and not clear the global).
    let chunk = Chunk {
        constants: vec![Constant::Text("x".to_string()), Constant::Number(1.0)],
        main: redblue::bytecode::Block {
            name: "main".to_string(),
            kind: redblue::bytecode::BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                redblue::bytecode::Instruction {
                    opcode: Opcode::PushConst,
                    arg: 1,
                    aux: 0,
                    line: 1,
                },
                redblue::bytecode::Instruction {
                    opcode: Opcode::Store,
                    arg: 0,
                    aux: 0,
                    line: 2,
                },
                redblue::bytecode::Instruction {
                    opcode: Opcode::Drop,
                    arg: 0,
                    aux: 0,
                    line: 3,
                },
                redblue::bytecode::Instruction {
                    opcode: Opcode::Load,
                    arg: 0,
                    aux: 0,
                    line: 4,
                },
                redblue::bytecode::Instruction {
                    opcode: Opcode::Say,
                    arg: 0,
                    aux: 0,
                    line: 5,
                },
            ],
            blocks: Vec::new(),
        },
    };
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let bytecode_result = vm.run(&chunk);
    assert!(
        bytecode_result.is_ok(),
        "the VM must leave a global binding readable after DROP: {bytecode_result:?}"
    );
    let bytecode_output = vm.take_output();
    assert_eq!(bytecode_output, vec!["1".to_string()]);
    lower_block(&chunk.main, &chunk.constants).expect("drop must lower");
    for backend in compile_backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
    }
}

#[test]
fn edge_oversized_ir_is_refused_before_emission() {
    let instructions = (0..=MAX_NATIVE_INSTRUCTIONS)
        .map(|_| IrInstruction {
            offset: 0,
            result: None,
            op: IrOp::Nop,
        })
        .collect();
    let function = IrFunction {
        name: "too_big".to_string(),
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions,
            terminator: IrTerminator::Return(None),
        }],
        value_count: 0,
    };
    let constants: Vec<Constant> = Vec::new();
    for backend in compile_backends() {
        let error = match compile_function_with_backend(&function, &constants, backend) {
            Ok(_) => panic!("{backend:?} must refuse an oversized instruction stream"),
            Err(error) => error,
        };
        assert!(matches!(error, JitError::TooLarge(_)), "{error:?}");
        assert_eq!(error.label(), "TooLarge");
    }
}
