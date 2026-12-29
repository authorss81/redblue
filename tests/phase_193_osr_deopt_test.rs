//! Phase 193: On-Stack Replacement (OSR) and safe deoptimization bailouts.

use redblue::bytecode::jit::{compile_chunk, DeoptReason, JitError, OsrEntry};
use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{Block, BlockKind, Chunk, Constant, Instruction, Opcode};
use redblue::{compile_source, Error, Value};

fn compile(source: &str) -> redblue::bytecode::Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn run_vm(source: &str) -> (BytecodeVm, Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    (vm, result, output)
}

fn run_osr(source: &str, threshold: u32) -> (BytecodeVm, Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_hot_loop_threshold(threshold);
    vm.set_echo(false);
    vm.set_osr_enabled(true);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    (vm, result, output)
}

fn run_osr_with_limits(
    source: &str,
    threshold: u32,
    max_iterations: usize,
    max_steps: usize,
) -> (BytecodeVm, Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_hot_loop_threshold(threshold);
    vm.set_echo(false);
    vm.set_osr_enabled(true);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    (vm, result, output)
}

fn run_vm_with_limits(
    source: &str,
    max_iterations: usize,
    max_steps: usize,
) -> (Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    (result, output)
}

#[test]
fn osr_hot_loop_completes_with_vm_parity() {
    let source = "set i to 0\n\
         set total to 0\n\
         while i is less than 10\n\
             set i to i + 1\n\
             set total to total + i\n\
         end\n\
         say total\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline program must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 2);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["55".to_string()]);
    assert!(vm.osr_entries() >= 1, "the hot loop must enter native OSR");
    assert_eq!(vm.osr_bailouts(), 0, "pure numeric loop must not bail out");
    assert!(
        vm.osr_completions() >= 1,
        "native OSR must complete the block"
    );
}

#[test]
fn edge_zero_iteration_loop_never_enters_osr() {
    let source = "set total to 0\n\
         while total is less than 0\n\
             set total to total + 1\n\
         end\n\
         say total\n";
    let (vm, result, output) = run_osr(source, 1);
    assert!(result.is_ok());
    assert_eq!(output, vec!["0".to_string()]);
    assert_eq!(vm.osr_entries(), 0);
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 0);
}

#[test]
fn edge_repeated_bailouts_preserve_locals_and_iterations() {
    let source = "set i to 0\n\
         set acc to 0\n\
         while i is less than 8\n\
             set i to i + 1\n\
             if i is less than 4 then\n\
                 set acc to acc + i\n\
             else\n\
                 if i is equal to 4 then\n\
                     set acc to \"x\"\n\
                 else\n\
                     set acc to acc + \"y\"\n\
                 end\n\
             end\n\
         end\n\
         say acc\n\
         say i\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(baseline_result.is_ok(), "baseline must run");
    let (vm, result, output) = run_osr(source, 2);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(
        output, baseline_output,
        "bailouts must preserve locals and not duplicate iterations"
    );
    assert_eq!(
        output,
        vec!["xyyyy".to_string(), "8".to_string()],
        "exact final locals must be preserved through repeated bailouts"
    );
    assert!(
        vm.osr_bailouts() >= 2,
        "the type change must trigger repeated bailouts: {:?}",
        vm.osr_deopts()
    );
    assert!(
        vm.osr_deopts()
            .iter()
            .all(|(_, reason)| matches!(reason, DeoptReason::TypeMismatch { .. })),
        "the mid-loop type change must be classified as a type-mismatch bailout: {:?}",
        vm.osr_deopts()
    );
    assert!(vm.osr_completions() >= 1);
}

#[test]
fn edge_numeric_overflow_deopt_reconstructs_vm_frame() {
    let source = "set x to 1\n\
         set i to 0\n\
         while i is less than 4\n\
             set i to i + 1\n\
             set x to x * 9007199254740992\n\
         end\n\
         say x\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(baseline_result.is_ok(), "baseline must run");
    let (vm, result, output) = run_osr(source, 1);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert!(
        vm.osr_deopts()
            .iter()
            .any(|(_, reason)| matches!(reason, DeoptReason::NumericRange { .. })),
        "exceeding the safe integer range must bail out as a numeric range change: {:?}",
        vm.osr_deopts()
    );
}

#[test]
fn edge_osr_skips_nested_try_catch_function_frame_and_preserves_frames() {
    let source = "to crash_inside()\n\
             set i to 0\n\
             set acc to 0\n\
             while i is less than 8\n\
                 set i to i + 1\n\
                 if i is less than 4 then\n\
                     set acc to acc + i\n\
                 else\n\
                     if i is equal to 4 then\n\
                         set acc to \"boom\"\n\
                     else\n\
                         set bad to acc - 1\n\
                     end\n\
                 end\n\
             end\n\
             give back acc\n\
         end\n\
         set caught to \"no\"\n\
         try\n\
             try\n\
                 set result to crash_inside()\n\
                 say \"unreachable\"\n\
             catch inner\n\
                 set caught to \"inner\"\n\
             end\n\
         catch outer\n\
             set caught to \"outer\"\n\
         end\n\
         try\n\
             try\n\
                 set bad to 1 / 0\n\
             catch inner2\n\
                 say \"inner caught\"\n\
             end\n\
         catch outer2\n\
             say \"outer caught\"\n\
         end\n\
         say caught\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 2);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(
        output,
        vec!["inner caught".to_string(), "inner".to_string()]
    );
    assert_eq!(
        vm.osr_entries(),
        0,
        "a function frame called under nested try/catch must stay in the interpreted VM"
    );
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 0);
}

#[test]
fn edge_osr_rejects_unknown_entry_offset() {
    let chunk = compile("set i to 0\nwhile i is less than 2\nset i to i + 1\nend\n");
    let program = compile_chunk(&chunk).expect("valid chunk must compile");
    let entry = OsrEntry {
        entry_offset: 9999,
        bindings: Vec::new(),
        constants: Vec::new(),
        loop_iterations: Vec::new(),
        initial_steps: 0,
    };
    let error = match program.run_osr(&entry) {
        Ok(_) => panic!("an unknown OSR entry offset must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.label(), "InvalidIr", "{error}");
    assert!(
        error.message().contains("9999"),
        "the failure must name the missing entry offset: {error}"
    );
}

#[test]
fn edge_single_iteration_loop_enters_osr_at_threshold_boundary() {
    let source = "set i to 0\n\
         while i is less than 1\n\
             set i to i + 1\n\
         end\n\
         say i\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(baseline_result.is_ok(), "baseline must run");
    let (vm, result, output) = run_osr(source, 1);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["1".to_string()]);
    assert_eq!(vm.osr_entries(), 1);
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 1);
}

#[test]
fn edge_unicode_text_locals_survive_repeated_bailouts() {
    let source = "set i to 0\n\
         set label to \"caf\u{00e9}\"\n\
         while i is less than 4\n\
             set i to i + 1\n\
             if i is equal to 2 then\n\
                 set label to \"\u{1f680}\"\n\
             end\n\
             set label to label + \"\u{1f600}\"\n\
         end\n\
         say label\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(baseline_result.is_ok(), "baseline must run");
    let (vm, result, output) = run_osr(source, 1);
    assert!(result.is_ok(), "OSR program must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(
        output,
        vec!["\u{1f680}\u{1f600}\u{1f600}\u{1f600}".to_string()]
    );
    assert!(
        vm.osr_bailouts() >= 2,
        "text additions must bail out instead of running with integer tags"
    );
}

#[test]
fn edge_repeat_until_loop_enters_osr_and_completes_with_vm_parity() {
    let source = "set i to 0\n\
         repeat\n\
             set i to i + 1\n\
         until i is greater than or equal to 8\n\
         say i\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline repeat loop must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 1);
    assert!(result.is_ok(), "OSR repeat loop must run: {result:?}");
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["8".to_string()]);
    assert!(
        vm.osr_entries() >= 1,
        "the hot repeat loop must enter native OSR"
    );
    assert_eq!(
        vm.osr_bailouts(),
        0,
        "a numeric repeat loop must not bail out"
    );
    assert!(
        vm.osr_completions() >= 1,
        "native OSR must complete the repeat loop"
    );
}

#[test]
fn edge_osr_skips_called_function_frames_and_returns_to_caller() {
    let source = "to sum_to(limit)\n\
         set i to 0\n\
         set total to 0\n\
         while i is less than limit\n\
             set i to i + 1\n\
             set total to total + i\n\
         end\n\
         give back total\n\
     end\n\
     to wrap(n)\n\
         give back sum_to(n) + 1\n\
     end\n\
     say wrap(10)\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline called function must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 2);
    assert!(
        result.is_ok(),
        "called function must still complete and return: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["56".to_string()]);
    assert_eq!(
        vm.osr_entries(),
        0,
        "OSR is restricted to the top-level main frame so DROP-scoped function locals stay in the VM"
    );
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 0);
}

#[test]
fn edge_bailout_inside_nested_loop_preserves_iteration_caps() {
    let source = "set outer to 0\n\
         set total to 0\n\
         set label to \"\"\n\
         while outer is less than 10\n\
             set inner to 0\n\
             while inner is less than 5\n\
                 set inner to inner + 1\n\
                 if outer is equal to 0 then\n\
                     if inner is equal to 2 then\n\
                         set label to \"x\"\n\
                     else\n\
                         set label to label + \"y\"\n\
                     end\n\
                 end\n\
                 set total to total + 1\n\
             end\n\
             set outer to outer + 1\n\
         end\n\
         say total\n\
         say label\n";
    let (baseline_result, baseline_output) = run_vm_with_limits(source, 6, 100_000);
    assert!(
        baseline_result.is_err(),
        "the baseline outer loop must reach its iteration cap"
    );
    let (vm, result, output) = run_osr_with_limits(source, 1, 6, 100_000);
    assert!(
        result.is_err(),
        "the OSR outer loop must reach the same iteration cap"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string()),
        "the iteration cap must fire at the same loop and point with OSR enabled"
    );
    assert_eq!(
        output, baseline_output,
        "output before the cap must match the baseline VM"
    );
    assert!(
        vm.osr_entries() >= 1,
        "the nested loop must enter OSR before bailing out"
    );
    assert!(
        vm.osr_bailouts() >= 1,
        "the nested inner loop must bail out on the text addition"
    );
}

#[test]
fn edge_osr_loop_cap_matches_baseline_at_boundary() {
    let cases = [
        (
            "set i to 0\n\
             while i is less than 5\n\
                 set i to i + 1\n\
             end\n\
             say i\n",
            "while",
            true,
        ),
        (
            "set i to 0\n\
             repeat\n\
                 set i to i + 1\n\
             until i is greater than or equal to 5\n\
             say i\n",
            "repeat",
            true,
        ),
        (
            "set i to 0\n\
             while i is less than 6\n\
                 set i to i + 1\n\
             end\n\
             say i\n",
            "while",
            false,
        ),
        (
            "set i to 0\n\
             repeat\n\
                 set i to i + 1\n\
             until i is greater than or equal to 6\n\
             say i\n",
            "repeat",
            false,
        ),
    ];
    for (source, kind, exact_cap) in cases {
        let (baseline_result, baseline_output) = run_vm_with_limits(source, 5, 100_000);
        let (vm, result, output) = run_osr_with_limits(source, 1, 5, 100_000);
        assert_eq!(
            result.as_ref().map_err(|error| error.to_string()),
            baseline_result.as_ref().map_err(|error| error.to_string()),
            "OSR parity at max_iterations=5 for {kind} ({exact_cap})"
        );
        assert_eq!(
            output, baseline_output,
            "OSR output parity at max_iterations=5 for {kind} ({exact_cap})"
        );
        assert!(
            vm.osr_entries() >= 1,
            "the capped {kind} loop must actually enter OSR"
        );
        if exact_cap {
            assert!(
                result.is_ok(),
                "exactly max_iterations turns must be allowed"
            );
            assert_eq!(output, vec!["5".to_string()]);
        } else {
            let error = result.expect_err("one turn past the cap must fail");
            assert!(matches!(error, Error::Limit(..)));
            assert_eq!(
                error.message(),
                format!("Maximum of 5 iterations reached in a '{kind}' loop")
            );
        }
    }
}

#[test]
fn edge_osr_loop_uses_preheader_bindings_without_zero_substitution() {
    let source = "set limit to 10\n\
         set step to 3\n\
         set i to 0\n\
         set total to 0\n\
         while i is less than limit\n\
             set i to i + step\n\
             set total to total + i\n\
         end\n\
         say total\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline preheader binding program must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 2);
    assert!(
        result.is_ok(),
        "OSR preheader binding program must run: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["30".to_string()]);
    assert!(vm.osr_entries() >= 1);
    assert_eq!(vm.osr_bailouts(), 0);
    assert!(
        vm.osr_completions() >= 1,
        "the loop using preheader bindings must complete natively"
    );
}

fn osr_unsupported_chunk() -> Chunk {
    Chunk {
        constants: vec![
            Constant::Number(0.0),
            Constant::Number(3.0),
            Constant::Number(1.0),
            Constant::Text("i".to_string()),
        ],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                Instruction {
                    opcode: Opcode::PushConst,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::PushConst,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Store,
                    arg: 3,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Load,
                    arg: 3,
                    aux: 0,
                    line: 2,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::PushConst,
                    arg: 1,
                    aux: 0,
                    line: 2,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Less,
                    arg: 0,
                    aux: 0,
                    line: 2,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::JumpIfFalse,
                    arg: 12,
                    aux: 0,
                    line: 2,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Load,
                    arg: 3,
                    aux: 0,
                    line: 3,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::PushConst,
                    arg: 2,
                    aux: 0,
                    line: 3,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Add,
                    arg: 0,
                    aux: 0,
                    line: 3,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Store,
                    arg: 3,
                    aux: 0,
                    line: 3,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Jump,
                    arg: 3,
                    aux: 0,
                    line: 3,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Load,
                    arg: 3,
                    aux: 0,
                    line: 4,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Say,
                    arg: 0,
                    aux: 0,
                    line: 4,
                    column: 1,
                },
            ],
            blocks: Vec::new(),
        },
    }
}

#[test]
fn edge_osr_unsupported_header_falls_back_and_caches_rejection() {
    let baseline_chunk = osr_unsupported_chunk();
    let mut baseline = BytecodeVm::new();
    baseline.set_echo(false);
    let baseline_result = baseline.run(&baseline_chunk);
    let baseline_output = baseline.take_output();
    assert!(
        baseline_result.is_ok(),
        "hand-built loop must run in the baseline VM: {baseline_result:?}"
    );
    assert_eq!(baseline_output, vec!["3".to_string()]);

    let chunk = osr_unsupported_chunk();
    let mut vm = BytecodeVm::with_hot_loop_threshold(1);
    vm.set_echo(false);
    vm.set_osr_enabled(true);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    assert!(
        result.is_ok(),
        "VM must keep interpreting an unsupported OSR header: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(
        vm.osr_entries(),
        0,
        "an unsupported header must not leave a successful entry counted"
    );
    assert_eq!(
        vm.osr_rejections(),
        1,
        "the unsupported header must be rejected once and cached for later backedges"
    );
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 0);
}

#[test]
fn edge_osr_unsupported_error_label_is_distinct_from_invalid_ir() {
    let chunk = osr_unsupported_chunk();
    let program = compile_chunk(&chunk).expect("valid chunk must compile");
    let entry = OsrEntry {
        entry_offset: 3,
        bindings: Vec::new(),
        constants: Vec::new(),
        loop_iterations: Vec::new(),
        initial_steps: 0,
    };
    let error = match program.run_osr(&entry) {
        Ok(_) => panic!("a non-zero-depth loop header must be unsupported for OSR"),
        Err(error) => error,
    };
    assert!(
        matches!(error, JitError::OsrUnsupported(_)),
        "expected OsrUnsupported, got {error:?}"
    );
    assert_eq!(error.label(), "UnsupportedOsr");
    assert!(
        error.message().starts_with("OSR entry unsupported:"),
        "unsupported entries must not be reported as invalid IR: {error}"
    );
}

#[test]
fn edge_osr_step_limit_matches_baseline_across_budget_boundaries() {
    let sources = [
        "set i to 0\n\
         set total to 0\n\
         while i is less than 6\n\
             set i to i + 1\n\
             set total to total + i\n\
         end\n\
         set extra to total\n\
         set extra to extra + 1\n\
         set extra to extra + 1\n\
         say extra\n",
        "set i to 0\n\
         set label to \"a\"\n\
         while i is less than 6\n\
             set i to i + 1\n\
             if i is equal to 3 then\n\
                 set label to \"b\"\n\
             end\n\
             set label to label + \"y\"\n\
         end\n\
         set extra to label\n\
         set extra to extra + \"z\"\n\
         say extra\n",
    ];
    for source in sources {
        let mut entered_osr = false;
        for max_steps in 1..=120 {
            let (baseline_result, baseline_output) = run_vm_with_limits(source, 100_000, max_steps);
            let (vm, result, output) = run_osr_with_limits(source, 1, 100_000, max_steps);
            assert_eq!(
                result.as_ref().map_err(|error| error.to_string()),
                baseline_result.as_ref().map_err(|error| error.to_string()),
                "step-limit parity at max_steps={max_steps}"
            );
            assert_eq!(
                output, baseline_output,
                "step-limit output parity at max_steps={max_steps}"
            );
            if vm.osr_entries() >= 1 {
                entered_osr = true;
            }
        }
        assert!(
            entered_osr,
            "the hot loop must enter OSR for at least one step-budget boundary"
        );
    }
}

#[test]
fn edge_osr_skips_function_frame_parameters_and_loop_shadowing() {
    let source = "to compute(limit, step)\n\
         set i to 0\n\
         set total to 0\n\
         while i is less than limit\n\
             set i to i + step\n\
             set total to total + i\n\
         end\n\
         give back total + step\n\
     end\n\
     set limit to 99\n\
     say compute(10, 2)\n\
     say limit\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_ok(),
        "baseline function with shadowed parameters must run: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 1);
    assert!(
        result.is_ok(),
        "function with shadowed parameters must still run: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(output, baseline_output);
    assert_eq!(output, vec!["32".to_string(), "99".to_string()]);
    assert_eq!(
        vm.osr_entries(),
        0,
        "function frames with DROP-scoped locals must stay in the interpreted VM"
    );
    assert_eq!(vm.osr_bailouts(), 0);
    assert_eq!(vm.osr_completions(), 0);
}

#[test]
fn edge_osr_error_preserves_output_emitted_natively_before_limit() {
    let source = "set i to 0\n\
         while i is less than 500\n\
             set i to i + 1\n\
             say i\n\
         end\n";
    let (baseline_result, baseline_output) = run_vm_with_limits(source, 100_000, 40);
    assert!(
        baseline_result.is_err(),
        "baseline must hit the step budget: {baseline_result:?}"
    );
    let (_, result, output) = run_osr_with_limits(source, 1, 100_000, 40);
    assert!(
        result.is_err(),
        "OSR must hit the same step budget: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(
        output, baseline_output,
        "lines printed natively before the failing say/step must survive the error"
    );
    assert!(
        output.len() > 1,
        "the hot loop must have emitted lines after native OSR entry: {output:?}"
    );
}

#[test]
fn edge_osr_preserves_constant_bindings_across_native_entry() {
    let source = "constant LIMIT to 5\n\
         set i to 0\n\
         while i is less than LIMIT\n\
             set i to i + 1\n\
         end\n\
         set LIMIT to 9\n\
         say i\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_err(),
        "baseline must refuse to assign to the constant: {baseline_result:?}"
    );
    let (_, result, output) = run_osr(source, 1);
    assert!(
        result.is_err(),
        "OSR must refuse to assign to the constant: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(
        output, baseline_output,
        "a rejected constant assignment must not emit later output"
    );
}

#[test]
fn edge_osr_returns_native_declared_constant_after_deopt() {
    let source = "set i to 0\n\
         set label to 0\n\
         while i is less than 5\n\
             set i to i + 1\n\
             if i is equal to 2 then\n\
                 constant FIXED to 7\n\
             end\n\
             if i is equal to 3 then\n\
                 set label to \"x\"\n\
             end\n\
             if i is greater than 3 then\n\
                 set label to label + \"y\"\n\
             end\n\
         end\n\
         set FIXED to 8\n\
         say i\n";
    let (_, baseline_result, baseline_output) = run_vm(source);
    assert!(
        baseline_result.is_err(),
        "baseline must refuse to assign to the native-declared constant: {baseline_result:?}"
    );
    let (vm, result, output) = run_osr(source, 1);
    assert!(
        vm.osr_bailouts() >= 1,
        "the text addition must trigger a deopt before the constant is reassigned"
    );
    assert!(
        result.is_err(),
        "OSR must refuse to assign to the constant declared natively: {result:?}"
    );
    assert_eq!(
        result.as_ref().map_err(|error| error.to_string()),
        baseline_result.as_ref().map_err(|error| error.to_string())
    );
    assert_eq!(
        output, baseline_output,
        "a rejected constant assignment after deopt must match baseline output"
    );
}
