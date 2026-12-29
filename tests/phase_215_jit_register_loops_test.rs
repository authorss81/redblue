//! Phase 215: register/batched-guard JIT loops and multi-block recursive calls.

use redblue::bytecode::jit::{
    compile_chunk_with_backend, load_aot_chunk, BackendKind, JitError, MAX_NATIVE_CODE_BYTES,
};
use redblue::bytecode::vm::BytecodeVm;
use redblue::{compile_source, Error, Value};

fn compile(source: &str) -> redblue::bytecode::Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn bytecode_run(source: &str) -> (Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    (result, vm.take_output())
}

fn bytecode_run_limits(
    source: &str,
    max_iterations: usize,
    max_steps: usize,
) -> (Result<Value, Error>, Vec<String>) {
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_echo(false);
    let result = vm.run(&chunk);
    (result, vm.take_output())
}

fn backends() -> Vec<BackendKind> {
    let mut backends = vec![BackendKind::Portable];
    if BackendKind::native_supported() {
        backends.insert(0, BackendKind::X86_64Native);
    }
    backends
}

#[test]
fn recursive_fib_24_runs_on_native_jit_with_vm_parity() {
    let source = "to fib(n)\n\
         if n <= 1 then\n\
             give back n\n\
         end\n\
         give back fib(n - 1) + fib(n - 2)\n\
     end\n\
     say fib(24)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert_eq!(bytecode_output, vec!["46368".to_string()]);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(bytecode_value, Value::Nothing());
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        if backend == BackendKind::X86_64Native {
            assert!(!program.machine_code().is_empty());
            assert!(program.machine_code().len() <= MAX_NATIVE_CODE_BYTES);
        }
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
        assert!(
            output.stats.int_fast_path_hits > 0,
            "{backend:?} recursion must exercise numeric fast paths: {:?}",
            output.stats
        );
    }
}

#[test]
fn tight_int_loop_hoists_step_and_loop_guards_without_abi_calls() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i is less than 1000\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert_eq!(bytecode_output, vec!["499500".to_string()]);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output);
        assert_eq!(
            output.value,
            bytecode_result.as_ref().unwrap().clone(),
            "{backend:?} value parity"
        );
        assert!(output.stats.int_fast_path_hits > 0);
        if backend == BackendKind::X86_64Native {
            assert_eq!(
                output.stats.runtime_calls, 0,
                "the numeric loop must not enter per-instruction ABI trampolines: {:?}",
                output.stats
            );
        }
    }
}

#[test]
fn edge_step_limit_matches_vm_after_guard_hoisting() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i is less than 100\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (baseline_result, _) = bytecode_run_limits(source, usize::MAX, 25);
    let baseline_error = baseline_result.expect_err("the step budget must end the loop");
    assert!(baseline_error.is_resource_limit());
    assert_eq!(baseline_error.label(), "RuntimeError");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .with_limits(usize::MAX, 25)
            .run(&[])
            .expect_err("native step budget must fail");
        let error = match error {
            JitError::Runtime(error) => error,
            other => panic!("expected Runtime(LimitError), got {other:?}"),
        };
        assert!(error.is_resource_limit());
        assert_eq!(error.label(), baseline_error.label());
        assert_eq!(
            error.message(),
            baseline_error.message(),
            "{backend:?} exact limit message parity"
        );
    }
}

#[test]
fn edge_loop_cap_matches_vm_after_guard_hoisting() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i is less than 100\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let (baseline_result, _) = bytecode_run_limits(source, 7, usize::MAX);
    let baseline_error = baseline_result.expect_err("the loop cap must end the loop");
    assert!(baseline_error.is_resource_limit());
    assert_eq!(baseline_error.label(), "RuntimeError");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .with_limits(7, usize::MAX)
            .run(&[])
            .expect_err("native loop cap must fail");
        let error = match error {
            JitError::Runtime(error) => error,
            other => panic!("expected Runtime(LimitError), got {other:?}"),
        };
        assert!(error.is_resource_limit());
        assert_eq!(error.label(), baseline_error.label());
        assert_eq!(
            error.message(),
            baseline_error.message(),
            "{backend:?} exact limit message parity"
        );
    }
}

#[test]
fn edge_step_limit_boundary_matches_vm_progress() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i is less than 6\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let chunk = compile(source);
    let vm_outcomes: Vec<_> = (1..=48usize)
        .map(|budget| {
            let mut vm = BytecodeVm::with_limits(usize::MAX, budget);
            vm.set_echo(false);
            let result = vm.run(&chunk);
            (result, vm.take_output())
        })
        .collect();
    let first_ok = vm_outcomes
        .iter()
        .position(|(result, _)| result.is_ok())
        .expect("some step budget must let the loop finish");
    let first_ok_budget = first_ok + 1;
    assert!(first_ok > 0, "the loop cannot finish with zero step budget");
    assert!(
        vm_outcomes[first_ok - 1].0.is_err(),
        "budget {first_ok_budget} is the first that finishes; the previous one must fail"
    );
    assert!(
        vm_outcomes[first_ok - 1].1.is_empty(),
        "the failing budget must stop before the final say"
    );
    assert_eq!(
        vm_outcomes[first_ok].1,
        vec!["15".to_string()],
        "budget {first_ok_budget} must complete with the full output"
    );
    assert!(
        vm_outcomes[..first_ok]
            .iter()
            .all(|(result, output)| result.is_err() && output.is_empty()),
        "smaller step budgets must all stop before the final say"
    );
    assert!(
        vm_outcomes[first_ok..]
            .iter()
            .all(|(result, output)| result.is_ok() && *output == vec!["15".to_string()]),
        "larger step budgets must all finish with the same output"
    );
    for backend in backends() {
        let mut program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        for (index, (vm_result, vm_output)) in vm_outcomes.iter().enumerate() {
            let budget = index + 1;
            program.set_max_iterations(usize::MAX);
            program.set_max_steps(budget);
            match (vm_result, program.run(&[])) {
                (Ok(vm_value), Ok(output)) => {
                    assert_eq!(
                        &output.output, vm_output,
                        "{backend:?} output parity at step budget {budget}"
                    );
                    assert_eq!(
                        &output.value, vm_value,
                        "{backend:?} value parity at step budget {budget}"
                    );
                }
                (Err(vm_error), Err(JitError::Runtime(error))) => {
                    assert_eq!(
                        vm_error.label(),
                        error.label(),
                        "{backend:?} error label at step budget {budget}"
                    );
                    assert_eq!(
                        vm_error.message(),
                        error.message(),
                        "{backend:?} error message at step budget {budget}"
                    );
                }
                (vm_result, outcome) => panic!(
                    "{backend:?} outcome mismatch at step budget {budget}: VM {vm_result:?} vs {outcome:?}"
                ),
            }
        }
    }
}

#[test]
fn edge_loop_cap_boundary_matches_vm_progress() {
    let source = "set total to 0\n\
         set i to 0\n\
         while i is less than 8\n\
             set total to total + i\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let chunk = compile(source);
    let vm_outcomes: Vec<_> = (1..=12usize)
        .map(|cap| {
            let mut vm = BytecodeVm::with_limits(cap, usize::MAX);
            vm.set_echo(false);
            let result = vm.run(&chunk);
            (result, vm.take_output())
        })
        .collect();
    assert!(
        vm_outcomes[6].0.is_err(),
        "a loop cap of 7 must stop the 8th iteration"
    );
    let (at_cap_result, at_cap_output) = &vm_outcomes[7];
    assert!(
        at_cap_result.is_ok(),
        "a loop cap of 8 must allow exactly 8 iterations"
    );
    assert_eq!(at_cap_output, &vec!["28".to_string()]);
    assert!(
        vm_outcomes[..7]
            .iter()
            .all(|(result, output)| result.is_err() && output.is_empty()),
        "caps below 8 must all stop before the final say"
    );
    assert!(
        vm_outcomes[7..]
            .iter()
            .all(|(result, output)| result.is_ok() && *output == vec!["28".to_string()]),
        "caps of 8 or more must all finish with the same output"
    );
    for backend in backends() {
        let mut program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        for (index, (vm_result, vm_output)) in vm_outcomes.iter().enumerate() {
            let cap = index + 1;
            program.set_max_iterations(cap);
            program.set_max_steps(usize::MAX);
            match (vm_result, program.run(&[])) {
                (Ok(vm_value), Ok(output)) => {
                    assert_eq!(
                        &output.output, vm_output,
                        "{backend:?} output parity at loop cap {cap}"
                    );
                    assert_eq!(
                        &output.value, vm_value,
                        "{backend:?} value parity at loop cap {cap}"
                    );
                }
                (Err(vm_error), Err(JitError::Runtime(error))) => {
                    assert_eq!(
                        vm_error.label(),
                        error.label(),
                        "{backend:?} error label at loop cap {cap}"
                    );
                    assert_eq!(
                        vm_error.message(),
                        error.message(),
                        "{backend:?} error message at loop cap {cap}"
                    );
                }
                (vm_result, outcome) => panic!(
                    "{backend:?} outcome mismatch at loop cap {cap}: VM {vm_result:?} vs {outcome:?}"
                ),
            }
        }
    }
}

#[test]
fn edge_impure_recursive_function_is_rejected() {
    let source = "to fib(n)\n\
         say n\n\
         if n <= 1 then\n\
             give back n\n\
         end\n\
         give back fib(n - 1) + fib(n - 2)\n\
     end\n\
     say fib(5)\n";
    let chunk = compile(source);
    for backend in backends() {
        let error = match compile_chunk_with_backend(&chunk, backend) {
            Ok(_) => panic!("an impure recursive function must be refused by {backend:?}"),
            Err(error) => error,
        };
        assert!(
            matches!(error, JitError::UnsupportedOperation(_)),
            "expected UnsupportedOperation from {backend:?}, got {error:?}"
        );
    }
}

#[test]
fn edge_recursive_two_argument_helper_matches_vm() {
    let source = "to accumulate(n, acc)\n\
         if n is 0 then\n\
             give back acc\n\
         end\n\
         give back accumulate(n - 1, acc + n)\n\
     end\n\
     say accumulate(20, 0)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert_eq!(bytecode_output, vec!["210".to_string()]);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
        assert!(output.stats.int_fast_path_hits > 0);
    }
}

#[test]
fn edge_recursive_helper_supports_unused_parameter() {
    let source = "to descend(unused, n)\n\
         if n is 0 then\n\
             give back 7\n\
         end\n\
         give back descend(unused, n - 1)\n\
     end\n\
     say descend(999, 12)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    assert_eq!(bytecode_output, vec!["7".to_string()]);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
    }
}

#[test]
fn edge_recursive_call_depth_limit_matches_vm() {
    let source = "to countdown(n)\n\
         if n is 0 then\n\
             give back 0\n\
         end\n\
         give back countdown(n - 1)\n\
     end\n\
     say countdown(10)\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_max_call_depth(4);
    vm.set_echo(false);
    let vm_error = vm
        .run(&chunk)
        .expect_err("the VM call-depth limit must stop recursion");
    assert!(vm_error.is_resource_limit());
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = program
            .with_max_call_depth(4)
            .run(&[])
            .expect_err("the compiled call-depth limit must stop recursion");
        let error = match error {
            JitError::Runtime(error) => error,
            other => panic!("expected Runtime(Limit(CallDepth)), got {other:?}"),
        };
        assert!(error.is_resource_limit());
        assert_eq!(error.label(), vm_error.label());
        assert_eq!(
            error.message(),
            vm_error.message(),
            "{backend:?} limit message parity"
        );
    }
}

#[test]
fn edge_sibling_recursive_helper_calls_release_call_depth() {
    let source = "to count(n)\n\
         if n is 0 then\n\
             give back 0\n\
         end\n\
         give back count(n - 1) + 1\n\
     end\n\
     set total to 0\n\
     set i to 0\n\
     while i is less than 10\n\
         set total to total + count(2)\n\
         set i to i + 1\n\
     end\n\
     say total\n";
    let chunk = compile(source);
    let mut vm = BytecodeVm::with_max_call_depth(6);
    vm.set_echo(false);
    let vm_value = vm
        .run(&chunk)
        .expect("ten sibling calls of depth 3 must fit a call-depth cap of 6 on the VM");
    let vm_output = vm.take_output();
    assert_eq!(vm_output, vec!["20".to_string()]);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .with_max_call_depth(6)
            .run(&[])
            .unwrap_or_else(|error| {
                panic!("{backend:?} sibling helper calls must release depth: {error:?}")
            });
        assert_eq!(output.output, vm_output, "{backend:?} output parity");
        assert_eq!(output.value, vm_value, "{backend:?} value parity");
    }
}

#[test]
fn edge_recursive_helpers_preserve_text_float_bool_and_nothing_values() {
    let source = "to text_walk(text, n)\n\
         if n is 0 then\n\
             give back text + \"✓\"\n\
         end\n\
         give back text_walk(text + \"a\", n - 1)\n\
     end\n\
     to float_walk(value, n)\n\
         if n is 0 then\n\
             give back value\n\
         end\n\
         give back float_walk(value + 0.5, n - 1)\n\
     end\n\
     to bool_walk(flag, n)\n\
         if n is 0 then\n\
             give back flag\n\
         end\n\
         give back bool_walk(not flag, n - 1)\n\
     end\n\
     to nothing_walk(value, n)\n\
         if n is 0 then\n\
             give back value\n\
         end\n\
         give back nothing_walk(value, n - 1)\n\
     end\n\
     say text_walk(\"héllo\", 3)\n\
     say text_walk(\"\", 0)\n\
     say float_walk(1.25, 3)\n\
     say bool_walk(yes, 3)\n\
     if nothing_walk(nothing, 2) then\n\
         say \"bad-nothing\"\n\
     else\n\
         say \"nothing-ok\"\n\
     end\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(
        bytecode_output,
        vec![
            "hélloaaa✓".to_string(),
            "✓".to_string(),
            "2.75".to_string(),
            "no".to_string(),
            "nothing-ok".to_string(),
        ]
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
    }
}

#[test]
fn edge_truthy_int_bool_float_and_boxed_values_match_vm() {
    let source = "set label to \"\"\n\
         if label then\n\
             say \"bad-empty-text\"\n\
         else\n\
             say \"empty-text\"\n\
         end\n\
         set label to \"x\"\n\
         if label then\n\
             say \"nonempty-text\"\n\
         end\n\
         set zero to 0\n\
         if zero then\n\
             say \"bad-zero\"\n\
         else\n\
             say \"zero-int\"\n\
         end\n\
         set flag to no\n\
         if flag then\n\
             say \"bad-no\"\n\
         else\n\
             say \"no-bool\"\n\
         end\n\
         set frac to 0.0\n\
         if frac then\n\
             say \"bad-zero-float\"\n\
         else\n\
             say \"zero-float\"\n\
         end\n\
         set flag to yes\n\
         if flag then\n\
             say \"yes-bool\"\n\
         end\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(
        bytecode_output,
        vec![
            "empty-text".to_string(),
            "nonempty-text".to_string(),
            "zero-int".to_string(),
            "no-bool".to_string(),
            "zero-float".to_string(),
            "yes-bool".to_string(),
        ]
    );
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(
            output.output, bytecode_output,
            "{backend:?} truthiness parity"
        );
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
    }
}

#[cfg(all(unix, target_arch = "x86_64"))]
#[test]
fn edge_aot_reload_recursive_helper_matches_vm() {
    let source = "to fib(n)\n\
         if n <= 1 then\n\
             give back n\n\
         end\n\
         give back fib(n - 1) + fib(n - 2)\n\
     end\n\
     say fib(12)\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(bytecode_output, vec!["144".to_string()]);
    let chunk = compile(source);
    let compiled = compile_chunk_with_backend(&chunk, BackendKind::X86_64Native)
        .expect("recursive helper must compile natively");
    let reloaded = load_aot_chunk(&chunk, compiled.machine_code(), compiled.aot_relocations())
        .expect("recursive helper AOT payload must load");
    let output = reloaded.run(&[]).expect("reloaded AOT program must run");
    assert_eq!(output.output, bytecode_output);
    assert_eq!(output.value, bytecode_value);
    assert!(output.stats.int_fast_path_hits > 0);
}

#[test]
fn edge_register_mapped_loop_with_three_variables_matches_vm() {
    let source = "set total to 0\n\
         set i to 0\n\
         set extra to 3\n\
         while i is less than 50\n\
             set extra to extra + 1\n\
             set total to total + i + extra\n\
             set i to i + 1\n\
         end\n\
         say total\n\
         say extra\n";
    let (bytecode_result, bytecode_output) = bytecode_run(source);
    let bytecode_value = bytecode_result.expect("bytecode must run");
    assert_eq!(bytecode_output.len(), 2);
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} run failed: {error}"));
        assert_eq!(output.output, bytecode_output, "{backend:?} output parity");
        assert_eq!(output.value, bytecode_value, "{backend:?} value parity");
        assert!(output.stats.int_fast_path_hits > 0);
    }
}

#[test]
fn edge_register_mapped_constant_rebinding_matches_vm() {
    let source = "constant total to 0\nset total to 1\nsay total\n";
    let (bytecode_result, _) = bytecode_run(source);
    let bytecode_error = bytecode_result.expect_err("bytecode must reject constant rebinding");
    assert_eq!(bytecode_error.label(), "RuntimeError");
    let chunk = compile(source);
    for backend in backends() {
        let program = compile_chunk_with_backend(&chunk, backend)
            .unwrap_or_else(|error| panic!("{backend:?} compile failed: {error}"));
        let error = match program.run(&[]) {
            Ok(_) => panic!("{backend:?} must reject constant rebinding"),
            Err(error) => error,
        };
        let error = match error {
            JitError::Runtime(error) => error,
            other => panic!("expected Runtime error from {backend:?}, got {other:?}"),
        };
        assert_eq!(error.label(), bytecode_error.label());
        assert_eq!(error.message(), bytecode_error.message());
    }
}
