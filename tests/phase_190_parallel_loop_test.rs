//! Phase 190 — explicit work-stealing `parallel for each` loops and ordered
//! `parallel.map` / `parallel.reduce` collection pipelines.

use redblue::bytecode::vm::BytecodeVm;

fn parse(source: &str) -> Result<redblue::parser::Program, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| format!("{e:?}"))?;
    redblue::parser::parse(tokens).map_err(|e| format!("{e:?}"))
}

fn walker_output(source: &str) -> Result<Vec<String>, String> {
    let program = parse(source)?;
    let (mut vm, outcome) = redblue::run_isolated(&program);
    let output = vm.take_output();
    outcome.map_err(|e| e.to_string())?;
    Ok(output)
}

fn vm_output(source: &str) -> Result<Vec<String>, String> {
    let program = parse(source)?;
    let chunk = redblue::bytecode::compile_program(&program).map_err(|e| format!("{e:?}"))?;
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let outcome = vm.run(&chunk);
    let output = vm.take_output();
    outcome.map_err(|e| e.to_string())?;
    Ok(output)
}

fn both_output(source: &str) -> Vec<String> {
    let walked = walker_output(source).unwrap_or_else(|e| panic!("walker failed: {e}\n{source}"));
    let vmmed = vm_output(source).unwrap_or_else(|e| panic!("bytecode VM failed: {e}\n{source}"));
    assert_eq!(walked, vmmed, "the two engines must agree on the output");
    walked
}

fn both_error(source: &str) -> String {
    let walked =
        walker_output(source).expect_err("the tree-walking engine must refuse the program");
    let vmmed = vm_output(source).expect_err("the bytecode VM must refuse the program");
    assert_eq!(
        walked, vmmed,
        "the two engines must refuse with the same message"
    );
    walked
}

fn error_message(error: &str) -> &str {
    error.lines().next().unwrap_or(error)
}

type EngineOutcome = (Result<(), String>, Vec<String>);
type EnginePair = (EngineOutcome, EngineOutcome);

fn both_outcome(source: &str) -> EnginePair {
    let program = parse(source).expect("source should parse");

    let (mut walker, walker_outcome) = redblue::run_isolated(&program);
    let walked_output = walker.take_output();
    let walked = walker_outcome.map(|_| ()).map_err(|e| e.to_string());

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vm_outcome = vm.run(&chunk);
    let vmmed_output = vm.take_output();
    let vmmed = vm_outcome.map(|_| ()).map_err(|e| e.to_string());

    ((walked, walked_output), (vmmed, vmmed_output))
}

fn both_with_limits(source: &str, max_iterations: usize, max_steps: usize) -> EnginePair {
    let program = parse(source).expect("source should parse");

    let mut walker = redblue::Vm::with_limits(max_iterations, max_steps);
    let walker_outcome = walker.run_quietly(&program);
    let walked_output = walker.take_output();
    let walked = walker_outcome.map(|_| ()).map_err(|e| e.to_string());

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_echo(false);
    let vm_outcome = vm.run(&chunk);
    let vmmed_output = vm.take_output();
    let vmmed = vm_outcome.map(|_| ()).map_err(|e| e.to_string());

    ((walked, walked_output), (vmmed, vmmed_output))
}

#[test]
fn parallel_for_each_preserves_item_order_in_output() {
    let source = r#"
parallel for each x in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
    say to_text(x * 10)
end
"#;
    assert_eq!(
        both_output(source),
        vec!["10", "20", "30", "40", "50", "60", "70", "80", "90", "100", "110", "120"]
    );
}

#[test]
fn parallel_map_and_reduce_are_ordered_and_deterministic() {
    let source = r#"
set items to [1, 2, 3, 4, 5, 6, 7, 8]
set double to to (x) give back x * 2 end
set doubled to parallel.map(items, double)
say to_text(length(doubled))
say to_text(doubled[0])
say to_text(doubled[7])
set add to to (a, b) give back a + b end
say to_text(parallel.reduce(items, add, 0))
say to_text(parallel.reduce(items, add))
set concat to to (a, b) give back a + b end
say parallel.reduce(["a", "b", "c", "d", "e", "f", "g", "h"], concat, "")
set words to ["héllo", "世界", "🎉"]
set decorate to to (word) give back "[" + word + "]" end
set decorated to parallel.map(words, decorate)
say decorated[0]
say decorated[1]
say decorated[2]
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["8", "2", "16", "36", "36", "abcdefgh", "[héllo]", "[世界]", "[🎉]"]
    );
    for _ in 0..4 {
        assert_eq!(
            both_output(source),
            output,
            "ordered map/reduce output must not depend on scheduling"
        );
    }
}

#[test]
fn edge_parallel_empty_and_singleton_lists() {
    let source = r#"
parallel for each x in []
    say "never"
end
set inc to to (x) give back x + 1 end
set empty to parallel.map([], inc)
say to_text(length(empty))
set single to parallel.map([41], inc)
say to_text(length(single))
say to_text(single[0])
set add to to (a, b) give back a + b end
say to_text(parallel.reduce([], add, 7))
say to_text(parallel.reduce([5], add))
say to_text(parallel.reduce([5], add, 10))
"#;
    assert_eq!(both_output(source), vec!["0", "1", "42", "7", "5", "15"]);
}

#[test]
fn edge_parallel_reduce_empty_without_start_is_rejected() {
    let source = r#"
set add to to (a, b) give back a + b end
say to_text(parallel.reduce([], add))
"#;
    let error = both_error(source);
    assert!(
        error.contains("parallel.reduce requires a non-empty list when no start value is given"),
        "unexpected error: {error}"
    );
}

#[test]
fn edge_parallel_worker_error_propagates_in_item_order() {
    let source = r#"
set divisor to to (x)
    say to_text(10 / x)
    give back 10 / x
end
set result to parallel.map([2, 0, 5, 0], divisor)
say "unreachable"
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    let walked_error = walked.expect_err("walker must propagate the worker failure");
    let vmmed_error = vmmed.expect_err("bytecode VM must propagate the worker failure");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Division by zero"),
        "unexpected error: {walked_error}"
    );
    assert_eq!(walked_output, vec!["5"]);
    assert_eq!(vmmed_output, vec!["5"]);
}

#[test]
fn edge_parallel_out_of_bounds_worker_error_is_clean() {
    let source = r#"
set items to [10, 20]
parallel for each x in items
    say to_text(items[99])
end
"#;
    let ((walked, _), (vmmed, _)) = both_outcome(source);
    let walked_error = walked.expect_err("walker must report the out-of-bounds access");
    let vmmed_error = vmmed.expect_err("bytecode VM must report the out-of-bounds access");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        !walked_error.to_lowercase().contains("panic"),
        "out-of-bounds access must be a clean error: {walked_error}"
    );
    assert!(
        walked_error.contains("Index 99 is out of bounds"),
        "unexpected error: {walked_error}"
    );
}

#[test]
fn edge_parallel_outer_mutation_rejected_by_analyzer() {
    let source = r#"
set total to 0
parallel for each x in [1, 2, 3]
    set total to total + x
end
say to_text(total)
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("the analyzer must refuse outer-variable mutation inside parallel for each")
        .to_string();
    assert!(
        error.contains("parallel for each cannot mutate outer variable 'total'"),
        "unexpected analyzer error: {error}"
    );

    let property_source = r#"
set box to { total: 0 }
parallel for each x in [1, 2, 3]
    set box.total to box.total + x
end
"#;
    let program = parse(property_source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("the analyzer must refuse shared-record mutation inside parallel for each")
        .to_string();
    assert!(
        error.contains("parallel for each cannot mutate shared object 'box'"),
        "unexpected analyzer error: {error}"
    );
}

#[test]
fn edge_parallel_send_is_rejected_inside_parallel_body() {
    let source = r#"
set c to new channel
parallel for each x in [1, 2, 3]
    send x to c
end
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("the analyzer must refuse channel send inside parallel for each")
        .to_string();
    assert!(
        error.contains("parallel for each cannot send to a channel"),
        "unexpected analyzer error: {error}"
    );
    let allowed = r#"
set c to new channel
parallel for each x in [1, 2, 3]
    say to_text(x)
end
send 7 to c
say receive from c
"#;
    assert_eq!(both_output(allowed), vec!["1", "2", "3", "7"]);
}

#[test]
fn edge_parallel_send_in_nested_callable_is_rejected() {
    let source = r#"
set c to new channel
parallel for each x in [1, 2, 3]
    set leak to to ()
        send 1 to c
        give back 1
    end
    say to_text(leak())
end
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err(
            "the analyzer must refuse channel send inside a callable nested in a parallel body",
        )
        .to_string();
    assert!(
        error.contains("parallel for each cannot send to a channel"),
        "unexpected analyzer error: {error}"
    );
}

#[test]
fn edge_parallel_called_mutation_stays_isolated() {
    let source = r#"
set total to 0
to bump()
    set total to total + 1
    give back total
end
set results to parallel.map([1, 2, 3, 4], to (x) give back bump() + x end)
say to_text(total)
say to_text(results[0])
say to_text(results[1])
say to_text(results[2])
say to_text(results[3])
"#;
    assert_eq!(both_output(source), vec!["0", "2", "3", "4", "5"]);
}

#[test]
fn edge_parallel_type_mismatch_and_wrong_arity_are_clean() {
    let non_list = r#"
parallel for each x in 5
    say to_text(x)
end
"#;
    let error = both_error(non_list);
    assert!(
        error.contains("parallel.for_each expects a list"),
        "unexpected error: {error}"
    );

    let wrong_arity = r#"
set bad to to () give back 1 end
set values to parallel.map([1, 2], bad)
"#;
    let error = both_error(wrong_arity);
    assert!(
        error.contains("expects a function with 1 parameter"),
        "unexpected error: {error}"
    );
}

#[test]
fn edge_parallel_iteration_limit_is_enforced() {
    let source = r#"
parallel for each x in [1, 2, 3, 4, 5]
    say to_text(x)
end
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_with_limits(source, 2, 100_000);
    let walked_error = walked.expect_err("walker must enforce the iteration limit");
    let vmmed_error = vmmed.expect_err("bytecode VM must enforce the iteration limit");
    assert_eq!(walked_error, vmmed_error);
    assert!(
        walked_error.contains("Maximum of 2 iterations reached"),
        "unexpected error: {walked_error}"
    );
    assert!(walked_output.is_empty());
    assert!(vmmed_output.is_empty());
}

#[test]
fn edge_parallel_malformed_syntax_is_rejected() {
    let range_source = r#"
parallel for each x from 1 to 3
    say to_text(x)
end
"#;
    let error = parse(range_source).expect_err("parallel range loops are not a list loop");
    assert!(
        error.contains("parallel for each only supports"),
        "unexpected parser error: {error}"
    );

    let missing_end = r#"
parallel for each x in [1, 2]
    say to_text(x)
"#;
    assert!(
        parse(missing_end).is_err(),
        "an unclosed parallel for each must be rejected by the parser"
    );

    let missing_variable = "parallel for each in [1, 2]\nsay 1\nend\n";
    assert!(
        parse(missing_variable).is_err(),
        "a missing loop variable must be rejected by the parser"
    );
}

#[test]
fn edge_parallel_nested_loops_and_parenthesized_identifiers() {
    let source = r#"
set rows to [[1, 2], [3, 4]]
parallel for each row in rows
    parallel for each value in row
        say to_text(value)
    end
end
set parallel to 9
say to_text(parallel)
set row_count to length(parallel.map(rows, to (r) give back length(r) end))
say to_text(row_count)
"#;
    assert_eq!(both_output(source), vec!["1", "2", "3", "4", "9", "2"]);
}

#[test]
fn parallel_for_each_formats_canonically_and_round_trips() {
    let source = "parallel for each x in [1,2]\nsay to_text(x)\nend\n";
    let formatted = redblue::formatter::format(source).expect("source should format");
    assert!(
        formatted.contains("parallel for each x in [1, 2]"),
        "unexpected formatted output: {formatted}"
    );
    let formatted_again =
        redblue::formatter::format(&formatted).expect("formatted source should format again");
    assert_eq!(formatted, formatted_again);
    parse(&formatted).expect("formatted parallel loop should parse");
}

#[test]
fn edge_parallel_reduce_small_list_matches_left_fold() {
    let source = r#"
set subtract to to (a, b) give back a - b end
say to_text(parallel.reduce([10, 3, 2], subtract))
say to_text(parallel.reduce([10, 3, 2], subtract, 100))
"#;
    assert_eq!(both_output(source), vec!["5", "85"]);
}

#[test]
fn edge_parallel_loop_local_binding_does_not_leak() {
    let source = r#"
parallel for each x in [1, 2, 3]
    set y to x * 2
    say to_text(y)
end
say to_text(y)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    let walked_error = walked.expect_err("iteration-local binding must not escape the loop");
    let vmmed_error = vmmed.expect_err("iteration-local binding must not escape the loop");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Unknown variable 'y'"),
        "unexpected error: {walked_error}"
    );
    assert_eq!(walked_output, vec!["2", "4", "6"]);
    assert_eq!(vmmed_output, vec!["2", "4", "6"]);
}

#[test]
fn edge_parallel_for_each_non_callable_callback_is_clean() {
    let source = r#"
parallel.for_each([1, 2], 5)
"#;
    let error = both_error(source);
    assert!(
        error.contains("parallel.for_each expects a function as its second argument"),
        "unexpected error: {error}"
    );
}

#[test]
fn edge_parallel_collection_workers_share_one_step_budget() {
    let map_source = r#"
set work to to (x)
    set n to 0
    repeat 4 times
        set n to n + 1
    end
    give back n + x
end
say to_text(length(parallel.map([1, 2, 3, 4, 5, 6, 7, 8], work)))
"#;
    let map_generous = both_with_limits(map_source, 1_000, 1_000);
    assert_eq!(map_generous.0, (Ok(()), vec!["8".to_string()]));
    assert_eq!(map_generous.1, map_generous.0);
    let ((walked, _), (vmmed, _)) = both_with_limits(map_source, 1_000, 25);
    let walked_error = walked.expect_err("map workers must share the program step budget");
    let vmmed_error = vmmed.expect_err("bytecode map workers must share the step budget");
    assert_eq!(
        error_message(&walked_error),
        error_message(&vmmed_error),
        "both engines must agree on the step-budget refusal"
    );
    assert!(
        walked_error.contains("Step budget of 25"),
        "unexpected step-budget error: {walked_error}"
    );

    let reduce_source = r#"
set work to to (acc, item)
    set n to 0
    repeat 4 times
        set n to n + 1
    end
    give back acc + item + n - 4
end
say to_text(parallel.reduce([1, 2, 3, 4, 5, 6, 7, 8], work, 0))
"#;
    let reduce_generous = both_with_limits(reduce_source, 1_000, 1_000);
    assert_eq!(reduce_generous.0, (Ok(()), vec!["36".to_string()]));
    assert_eq!(reduce_generous.1, reduce_generous.0);
    let ((walked, _), (vmmed, _)) = both_with_limits(reduce_source, 1_000, 25);
    let walked_error = walked.expect_err("reduce workers must share the program step budget");
    let vmmed_error = vmmed.expect_err("bytecode reduce workers must share the step budget");
    assert_eq!(
        error_message(&walked_error),
        error_message(&vmmed_error),
        "both engines must agree on the step-budget refusal"
    );
    assert!(
        walked_error.contains("Step budget of 25"),
        "unexpected step-budget error: {walked_error}"
    );
}

#[test]
fn edge_parallel_iteration_limit_names_the_collection_method() {
    let map_source = r#"
set double to to (x) give back x * 2 end
set doubled to parallel.map([1, 2, 3], double)
"#;
    let ((walked, _), (vmmed, _)) = both_with_limits(map_source, 2, 100_000);
    let walked_error = walked.expect_err("map must enforce the iteration limit");
    let vmmed_error = vmmed.expect_err("bytecode map must enforce the iteration limit");
    assert_eq!(walked_error, vmmed_error);
    assert!(
        walked_error.contains("Maximum of 2 iterations reached in parallel.map"),
        "unexpected map iteration-limit error: {walked_error}"
    );

    let reduce_source = r#"
set add to to (a, b) give back a + b end
set total to parallel.reduce([1, 2, 3], add, 0)
"#;
    let ((walked, _), (vmmed, _)) = both_with_limits(reduce_source, 2, 100_000);
    let walked_error = walked.expect_err("reduce must enforce the iteration limit");
    let vmmed_error = vmmed.expect_err("bytecode reduce must enforce the iteration limit");
    assert_eq!(walked_error, vmmed_error);
    assert!(
        walked_error.contains("Maximum of 2 iterations reached in parallel.reduce"),
        "unexpected reduce iteration-limit error: {walked_error}"
    );
}

#[test]
fn edge_parallel_body_reads_enclosing_function_local() {
    let source = r#"
set prefix to "v="
to compute(scale)
    set offset to 10
    parallel for each x in [1, 2, 3]
        say prefix + to_text(x * scale + offset)
    end
    set mapped to parallel.map([1, 2], to (x) give back prefix + to_text(x * scale) end)
    say mapped[0]
    say mapped[1]
    set ran to parallel.run([to () give back scale + offset end])
    say to_text(ran[0])
    give back scale + offset
end
say to_text(compute(2))
"#;
    assert_eq!(
        both_output(source),
        vec!["v=12", "v=14", "v=16", "v=2", "v=4", "12", "12"]
    );
}

#[test]
fn edge_parallel_loop_is_not_shadowed_by_variable_named_parallel() {
    let source = r#"
set parallel to 5
parallel for each x in [1, 2, 3]
    say to_text(x)
end
say to_text(parallel)
"#;
    assert_eq!(both_output(source), vec!["1", "2", "3", "5"]);
}

#[test]
fn edge_parallel_bounded_step_budget_is_shared_in_flight() {
    let source = r#"
set noisy to to (x)
    say "item " + to_text(x)
    set n to 0
    repeat 4 times
        set n to n + 1
    end
    give back n + x
end
set result to parallel.map([1, 2, 3, 4, 5, 6, 7, 8], noisy)
"#;
    let mut baseline: Option<EnginePair> = None;
    for run in 0..20 {
        let pair = both_with_limits(source, 1_000, 25);
        let (walked, walked_output) = &pair.0;
        let (vmmed, vmmed_output) = &pair.1;
        let walked_error = walked
            .as_ref()
            .expect_err("the bounded map must exhaust the step budget");
        let vmmed_error = vmmed
            .as_ref()
            .expect_err("bytecode bounded map must exhaust the step budget");
        assert_eq!(
            error_message(walked_error),
            error_message(vmmed_error),
            "both engines must agree on the step-budget refusal on run {run}"
        );
        assert_eq!(
            walked_output, vmmed_output,
            "both engines must expose the same ordered prefix on run {run}"
        );
        assert!(
            walked_error.contains("Step budget of 25"),
            "unexpected step-budget error on run {run}: {walked_error}"
        );
        for output in [walked_output, vmmed_output] {
            assert!(
                output.len() <= 2,
                "workers must share one in-flight step budget, so at most the first two items may start printing, got: {output:?}"
            );
            for (index, line) in output.iter().enumerate() {
                assert_eq!(
                    line,
                    &format!("item {}", index + 1),
                    "the ordered merge may only expose a contiguous item prefix on run {run}, got: {output:?}"
                );
            }
        }
        match &baseline {
            Some(first) => {
                assert_eq!(
                    &pair.0, &first.0,
                    "tree-walking bounded step exhaustion must be identical on run {run}"
                );
                assert_eq!(
                    &pair.1, &first.1,
                    "bytecode bounded step exhaustion must be identical on run {run}"
                );
            }
            None => baseline = Some(pair),
        }
    }
}

#[test]
fn edge_parallel_map_enforces_output_limit_in_flight() {
    let source = r#"
set line to text.pad("x", 1000000, "x")
set noisy to to (x)
    say line
    say line
    say line
    give back x
end
set values to parallel.map([1, 2, 3, 4, 5, 6, 7, 8], noisy)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    let walked_error = walked.expect_err("map workers must share one output limit");
    let vmmed_error = vmmed.expect_err("bytecode map workers must share one output limit");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Output past the limit")
            && walked_error.contains(&redblue::wasm::MAX_OUTPUT_BYTES.to_string()),
        "unexpected output-limit error: {walked_error}"
    );
    for output in [&walked_output, &vmmed_output] {
        let bytes: usize = output.iter().map(|line| line.len() + 1).sum();
        assert!(
            bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
            "merged map output must never exceed the program limit, got {bytes} bytes"
        );
    }

    let caught_source = r#"
set line to text.pad("x", 1000000, "x")
set noisy to to (x)
    if x is 1 then
        try
            say line
            say line
            say line
            say line
            say line
            give back "unreached"
        catch error of Limit
            give back "caught"
        end
    end
    say "item " + to_text(x)
    give back "ok"
end
set values to parallel.map([1, 2, 3], noisy)
say to_text(length(values))
say to_text(values[0])
say to_text(values[1])
say to_text(values[2])
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(caught_source);
    walked.expect("walkers must charge output while map items are in flight");
    vmmed.expect("bytecode workers must charge output while map items are in flight");
    assert_eq!(
        walked_output, vmmed_output,
        "the two engines must merge caught-limit results identically"
    );
    let expected_tail = vec![
        "item 2".to_string(),
        "item 3".to_string(),
        "3".to_string(),
        "caught".to_string(),
        "ok".to_string(),
        "ok".to_string(),
    ];
    for output in [&walked_output, &vmmed_output] {
        assert_eq!(
            output.len(),
            10,
            "expected four retained million-byte lines, two item lines and four result lines, got: {} lines",
            output.len()
        );
        assert!(
            output[..4]
                .iter()
                .all(|line| line.len() == 1_000_000 && line.bytes().all(|byte| byte == b'x')),
            "the worker's four retained lines must be merged in item order"
        );
        assert_eq!(
            &output[4..],
            expected_tail.as_slice(),
            "item 1 must catch its private-buffer limit while items 2 and 3 succeed in item order"
        );
        let bytes: usize = output.iter().map(|line| line.len() + 1).sum();
        assert!(
            bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
            "caught in-flight output must fit the program limit, got {bytes} bytes"
        );
    }
}

#[test]
fn edge_parallel_body_rejects_break_skip_and_return() {
    let cases = [
        ("break", "parallel for each x in [1, 2]\n    break\nend\n"),
        ("skip", "parallel for each x in [1, 2]\n    skip\nend\n"),
        (
            "return",
            "parallel for each x in [1, 2]\n    return x\nend\n",
        ),
        (
            "give back",
            "parallel for each x in [1, 2]\n    give back x\nend\n",
        ),
    ];
    for (keyword, source) in cases {
        let program = parse(source).expect("source should parse before analysis");
        let error = redblue::analyzer::analyze(&program)
            .expect_err("the analyzer must reject loop and return control in a parallel body")
            .to_string();
        let expected = format!("'{keyword}' is not allowed inside a 'parallel for each' body");
        assert!(
            error.contains(&expected),
            "expected '{expected}' for {keyword}, got: {error}"
        );
    }

    let nested_loop_break = r#"
parallel for each row in [[1, 2, 3]]
    for each value in row
        if value is 2 then
            break
        end
        say to_text(value)
    end
end
"#;
    assert_eq!(both_output(nested_loop_break), vec!["1"]);

    let nested_literal_return = r#"
parallel for each x in [1, 2]
    set double to to (value) give back value * 2 end
    say to_text(double(x))
end
"#;
    assert_eq!(both_output(nested_literal_return), vec!["2", "4"]);
}

#[test]
fn edge_parallel_forward_declared_outer_binding_is_rejected() {
    let source = r#"
parallel for each x in [1, 2]
    set total to x
end
set total to 0
say to_text(total)
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("a forward-declared global assigned inside a parallel body must be refused")
        .to_string();
    assert!(
        error.contains("parallel for each cannot mutate outer variable 'total'"),
        "unexpected analyzer error: {error}"
    );

    let constant_source = r#"
parallel for each x in [1, 2]
    set LIMIT to x
end
constant LIMIT to 5
"#;
    let program = parse(constant_source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("a constant declared after the loop is still an outer binding")
        .to_string();
    assert!(
        error.contains("parallel for each cannot mutate outer variable 'LIMIT'"),
        "unexpected analyzer error: {error}"
    );

    let local_source = r#"
parallel for each x in [1, 2]
    set local to x
    say to_text(local)
end
"#;
    let program = parse(local_source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("a name bound only inside the parallel body must remain iteration-local");
}

#[test]
fn edge_parallel_loop_local_collides_with_function_local_binding() {
    let source = r#"
parallel for each x in [1, 2]
    set count to x
    say to_text(count)
end
to foo()
    set count to 0
    give back count
end
say to_text(foo())
"#;
    let program = parse(source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program).expect(
        "a function-local binding elsewhere in the program must not make the loop-local name \
         look like an outer binding",
    );
    assert_eq!(both_output(source), vec!["1", "2", "0"]);
}

#[test]
fn edge_parallel_nested_callable_may_assign_outer_binding() {
    let source = r#"
set total to 0
parallel for each x in [1, 2]
    set bump to to (value)
        set total to total + value
        give back total
    end
    say to_text(bump(x))
end
say to_text(total)
"#;
    let program = parse(source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("a callable nested inside a parallel body may assign an outer binding");
    assert_eq!(both_output(source), vec!["1", "2", "0"]);
}

#[test]
fn edge_parallel_output_aggregate_cap_bounds_every_chunk() {
    // Five one-item chunks each buffer their 838,860-byte line (+ newline)
    // privately under the 4 MiB program cap. The ordered merge is the sole
    // admission point for the total: the first four lines fit (3,355,444
    // bytes) and the fifth would exceed MAX_OUTPUT_BYTES by one byte, so the
    // merge deterministically keeps the first four lines and refuses the fifth.
    let source = r#"
set line to text.pad("x", 838860, "x")
set noisy to to (x)
    say line
    give back x
end
set values to parallel.map([1, 2, 3, 4, 5], noisy)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    let walked_error = walked.expect_err("walker must refuse aggregate output past the limit");
    let vmmed_error = vmmed.expect_err("bytecode VM must refuse aggregate output past the limit");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Output past the limit"),
        "unexpected error: {walked_error}"
    );
    assert_eq!(
        walked_output, vmmed_output,
        "both engines must agree on the ordered merged output prefix"
    );
    assert_eq!(
        walked_output.len(),
        4,
        "the ordered merge must admit the first four lines before the fifth exceeds the program cap"
    );
    for line in &walked_output {
        assert_eq!(line.len(), 838_860);
        assert!(line.bytes().all(|byte| byte == b'x'));
    }
    let expected_error = error_message(&walked_error).to_string();
    for run in 0..8 {
        let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
        let walked_error =
            walked.expect_err("walker must refuse aggregate output past the limit on every run");
        let vmmed_error = vmmed
            .expect_err("bytecode VM must refuse aggregate output past the limit on every run");
        assert_eq!(
            error_message(&walked_error),
            expected_error,
            "aggregate output refusal must not depend on thread scheduling on run {run}"
        );
        assert_eq!(
            error_message(&vmmed_error),
            expected_error,
            "bytecode aggregate output refusal must not depend on thread scheduling on run {run}"
        );
        assert_eq!(
            walked_output.len(),
            4,
            "walker merged output must be deterministic on run {run}"
        );
        assert_eq!(
            vmmed_output.len(),
            4,
            "bytecode merged output must be deterministic on run {run}"
        );
        for output in [&walked_output, &vmmed_output] {
            let bytes: usize = output.iter().map(|line| line.len() + 1).sum();
            assert!(
                bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
                "aggregate worker output must never exceed the program limit, got {bytes} bytes"
            );
            assert!(
                output
                    .iter()
                    .all(|line| line.len() == 838_860 && line.bytes().all(|byte| byte == b'x')),
                "merged output must contain only the first four chunk lines on run {run}"
            );
        }
    }
}

#[test]
fn edge_parallel_reduce_output_cap_is_enforced_at_ordered_merge() {
    // parallel.reduce over five items plans five one-item chunks. With a start
    // value only chunk 0 calls the reducer in a worker (producing its line);
    // every later chunk's single item becomes its partial without invoking the
    // reducer, so the remaining lines come from the parent's ordered partial
    // fold. All five reducer lines are admitted through the ordered merge,
    // which deterministically keeps the first four (3,355,444 bytes) and
    // refuses the fifth past MAX_OUTPUT_BYTES on both engines.
    let source = r#"
set line to text.pad("x", 838860, "x")
to noisy(total, x)
    say line
    give back total + x
end
set value to parallel.reduce([1, 2, 3, 4, 5], noisy, 0)
say to_text(value)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    let walked_error = walked.expect_err("walker must refuse reduce output past the limit");
    let vmmed_error = vmmed.expect_err("bytecode VM must refuse reduce output past the limit");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Output past the limit"),
        "unexpected error: {walked_error}"
    );
    assert_eq!(
        walked_output, vmmed_output,
        "both engines must agree on the ordered merged reduce output prefix"
    );
    assert_eq!(
        walked_output.len(),
        4,
        "the first four reducer lines fit the program cap at the ordered merge before the fifth is refused"
    );
    for line in &walked_output {
        assert_eq!(line.len(), 838_860);
        assert!(line.bytes().all(|byte| byte == b'x'));
    }
    let expected_error = error_message(&walked_error).to_string();
    for run in 0..3 {
        let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
        let walked_error =
            walked.expect_err("walker must refuse reduce output past the limit on every run");
        let vmmed_error =
            vmmed.expect_err("bytecode VM must refuse reduce output past the limit on every run");
        assert_eq!(
            error_message(&walked_error),
            expected_error,
            "reduce output refusal must be deterministic on run {run}"
        );
        assert_eq!(
            error_message(&vmmed_error),
            expected_error,
            "bytecode reduce output refusal must be deterministic on run {run}"
        );
        assert_eq!(walked_output.len(), 4);
        assert_eq!(vmmed_output.len(), 4);
        let bytes: usize = walked_output.iter().map(|line| line.len() + 1).sum();
        assert!(
            bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
            "merged reduce output must stay under the program limit, got {bytes} bytes"
        );
    }
}

#[test]
fn edge_parallel_output_cap_counts_newline_bytes() {
    let source = r#"
set line to text.pad("x", 1000000, "x")
set noisy to to (x)
    say line
    say line
    say line
    say line
    say line
    give back x
end
set values to parallel.map([1], noisy)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    assert!(
        walked.is_err(),
        "walker must count newline bytes toward the cap"
    );
    assert!(
        vmmed.is_err(),
        "bytecode VM must count newline bytes toward the cap"
    );
    let walked_error = walked.expect_err("walker must fail once the fifth line exceeds the cap");
    let vmmed_error = vmmed.expect_err("bytecode VM must fail once the fifth line exceeds the cap");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("Output past the limit"),
        "unexpected error: {walked_error}"
    );
    for output in [&walked_output, &vmmed_output] {
        let bytes: usize = output.iter().map(|line| line.len() + 1).sum();
        assert!(
            bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
            "merged output must respect the cap including newlines, got {bytes} bytes"
        );
    }
}

#[test]
fn edge_parallel_map_crosses_chunk_boundary_in_order() {
    let items: Vec<String> = (1..=70).map(|number| number.to_string()).collect();
    let source = format!(
        r#"
set items to [{}]
set double to to (x) give back x * 2 end
set mapped to parallel.map(items, double)
say to_text(length(mapped))
say to_text(mapped[0])
say to_text(mapped[63])
say to_text(mapped[64])
say to_text(mapped[69])
"#,
        items.join(", ")
    );
    assert_eq!(both_output(&source), vec!["70", "2", "128", "130", "140"]);
}

#[test]
fn edge_parallel_map_rejects_non_list_iterable_with_failure() {
    let source = r#"
set double to to (x) give back x * 2 end
set values to parallel.map(42, double)
say "unreachable"
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    assert!(
        walked.is_err(),
        "map must refuse a non-list iterable on the walker"
    );
    assert!(
        vmmed.is_err(),
        "map must refuse a non-list iterable on the bytecode VM"
    );
    let walked_error = walked.expect_err("walker must report the non-list iterable");
    let vmmed_error = vmmed.expect_err("bytecode VM must report the non-list iterable");
    assert_eq!(error_message(&walked_error), error_message(&vmmed_error));
    assert!(
        walked_error.contains("parallel.map expects a list as its first argument"),
        "unexpected error: {walked_error}"
    );
    assert!(walked_output.is_empty());
    assert!(vmmed_output.is_empty());
}

#[test]
fn edge_parallel_chunk_step_budget_bounds_work_per_chunk() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    let tag = SERIAL.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("rb-phase190-step-{}-{tag}", std::process::id()));
    let items: Vec<String> = (1..=640).map(|number| number.to_string()).collect();
    let source_for = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).expect("temp dir for bounded work");
        let dir_text = dir.to_string_lossy().replace('\\', "/");
        format!(
            r#"
set work to to (x)
    files.write("{dir_text}/item_" + to_text(x) + ".txt", "1")
    give back x
end
set values to parallel.map([{}], work)
"#,
            items.join(", ")
        )
    };
    let count_files = |dir: &std::path::Path| {
        std::fs::read_dir(dir)
            .expect("temp dir should be readable")
            .count()
    };

    let walker_dir = base.join("walker");
    let walker_source = source_for(&walker_dir);
    let walker_program = parse(&walker_source).expect("source should parse");
    let mut walker = redblue::Vm::with_limits(10_000, 12);
    let walker_error = walker
        .run_quietly(&walker_program)
        .expect_err("walker must exhaust the tight step budget")
        .to_string();
    let walker_count = count_files(&walker_dir);

    let vm_dir = base.join("vm");
    let vm_source = source_for(&vm_dir);
    let vm_program = parse(&vm_source).expect("source should parse");
    let chunk = redblue::bytecode::compile_program(&vm_program).expect("source should compile");
    let mut vm = BytecodeVm::with_limits(10_000, 12);
    vm.set_echo(false);
    let vm_error = vm
        .run(&chunk)
        .expect_err("bytecode VM must exhaust the tight step budget")
        .to_string();
    let vm_count = count_files(&vm_dir);
    let _ = std::fs::remove_dir_all(&base);

    assert!(
        walker_error.contains("Step budget of 12"),
        "unexpected walker error: {walker_error}"
    );
    assert!(
        vm_error.contains("Step budget of 12"),
        "unexpected bytecode error: {vm_error}"
    );
    assert_eq!(
        walker_count, vm_count,
        "both engines must execute the same bounded number of chunk items"
    );
    assert!(
        walker_count < 640,
        "a later item in a chunk must inherit the chunk's consumed step count, not reset it; ran {walker_count} items"
    );
    assert!(
        walker_count <= 18,
        "with at most 12 remaining steps and 64 chunks, at most 12 chunks receive a 1-step partition share (and the rest receive 0), each can write at most one speculative file, and ordered replay completes at most 6 two-step items; ran {walker_count} items"
    );
}

#[test]
fn edge_parallel_small_list_item_output_below_program_cap_succeeds() {
    // A single item may print most of the program output cap even though the
    // 3-item list is split into three one-item chunks. The merged output is
    // 2,000,008 bytes, well under MAX_OUTPUT_BYTES, so parallel.map must
    // succeed with the same ordered output on both engines; per-chunk output
    // charges share the ordered program-wide gate rather than a 1/N partition.
    let source = r#"
set line to text.pad("x", 1000000, "x")
set noisy to to (x)
    if x is 1 then
        say line
        say line
    else
        say to_text(x)
    end
    give back x
end
set values to parallel.map([1, 2, 3], noisy)
say to_text(length(values))
"#;
    let output = both_output(source);
    assert_eq!(
        output.len(),
        5,
        "expected two big lines, two short lines, and the mapped length, got {} lines",
        output.len()
    );
    assert!(output[..2]
        .iter()
        .all(|line| line.len() == 1_000_000 && line.bytes().all(|byte| byte == b'x')));
    assert_eq!(&output[2..], &["2", "3", "3"]);
    let bytes: usize = output.iter().map(|line| line.len() + 1).sum();
    assert!(
        bytes <= redblue::wasm::MAX_OUTPUT_BYTES,
        "merged output must stay under the program cap, got {bytes} bytes"
    );
}

#[test]
fn edge_parallel_heavy_item_fits_program_step_budget() {
    // The first item alone spends more than its chunk's partition allowance
    // (max_steps / chunk_count), so the chunk is incomplete and the item is
    // replayed at the ordered merge against the full remaining program budget;
    // the whole program fits inside max_steps, so the loop must succeed.
    let map_source = r#"
set work to to (x)
    if x is 1 then
        set n to 0
        repeat 2000 times
            set n to n + 1
        end
    end
    give back x
end
set values to parallel.map([1, 2, 3], work)
say to_text(values[0])
say to_text(values[1])
say to_text(values[2])
"#;
    let map_result = both_with_limits(map_source, 100_000, 10_000);
    assert_eq!(
        map_result.0,
        (
            Ok(()),
            vec!["1".to_string(), "2".to_string(), "3".to_string()]
        )
    );
    assert_eq!(map_result.1, map_result.0);

    let reduce_source = r#"
set add to to (a, b)
    if b is 1 then
        set n to 0
        repeat 2000 times
            set n to n + 1
        end
    end
    give back a + b
end
set value to parallel.reduce([1, 2, 3], add, 0)
say to_text(value)
"#;
    let reduce_result = both_with_limits(reduce_source, 100_000, 10_000);
    assert_eq!(reduce_result.0, (Ok(()), vec!["6".to_string()]));
    assert_eq!(reduce_result.1, reduce_result.0);
}

#[test]
fn edge_parallel_reduce_at_most_64_items_matches_left_fold() {
    let items: Vec<String> = (1..=64).map(|number| number.to_string()).collect();
    let source = format!(
        r#"
set subtract to to (a, b) give back a - b end
say to_text(parallel.reduce([{}], subtract))
say to_text(parallel.reduce([{}], subtract, 1000))
"#,
        items.join(", "),
        items.join(", ")
    );
    assert_eq!(both_output(&source), vec!["-2078", "-1080"]);
}

#[test]
fn edge_parallel_reduce_over_64_items_folds_chunks_deterministically() {
    let items: Vec<String> = (1..=70).map(|number| number.to_string()).collect();
    let source = format!(
        r#"
set subtract to to (a, b) give back a - b end
say to_text(parallel.reduce([{}], subtract))
say to_text(parallel.reduce([{}], subtract, 0))
say to_text(parallel.reduce([{}], subtract, 1000))
"#,
        items.join(", "),
        items.join(", "),
        items.join(", ")
    );
    // planned_chunks(70) makes six two-item chunks followed by 58 one-item
    // chunks. Each chunk folds left in item order and the partials fold left
    // in chunk order, so non-associative subtraction pins the documented
    // chunk-fold result (-2403, -2405, -1405) rather than sequential left
    // folding (-2483, -2483, -1483).
    let expected = vec!["-2403", "-2405", "-1405"];
    assert_eq!(both_output(&source), expected);
    for _ in 0..3 {
        assert_eq!(
            both_output(&source),
            expected,
            "chunk-folded reduce output must not depend on scheduling"
        );
    }
}

#[test]
fn edge_parallel_reduce_empty_without_start_reports_failure() {
    let source = r#"
set add to to (a, b) give back a + b end
set total to parallel.reduce([], add)
say to_text(total)
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    assert!(
        walked.is_err(),
        "walker must reject an empty reduce without a start value"
    );
    assert!(
        vmmed.is_err(),
        "bytecode VM must reject an empty reduce without a start value"
    );
    let walked_error = walked.expect_err("walker failure must carry a message");
    let vmmed_error = vmmed.expect_err("bytecode VM failure must carry a message");
    assert_eq!(walked_error, vmmed_error);
    assert!(
        walked_error.contains("non-empty list"),
        "unexpected error: {walked_error}"
    );
    assert!(walked_output.is_empty());
    assert!(vmmed_output.is_empty());
}

#[test]
fn edge_parallel_effectful_calls_rejected_by_analyzer() {
    let direct_loop = r#"
parallel for each x in [1, 2, 3]
    files.write("/tmp/unused-phase190", to_text(x))
end
"#;
    let inline_map = r#"
set values to parallel.map([1, 2, 3], to (x)
    files.write("/tmp/unused-phase190", to_text(x))
    give back x
end)
"#;
    let aliased_import = r#"
import files as f
set values to parallel.map([1, 2], to (x)
    f.write("/tmp/unused-phase190", to_text(x))
    give back x
end)
"#;
    let named_helper = r#"
to write_item(x)
    files.write("/tmp/unused-phase190", to_text(x))
    give back x
end
to work(x)
    give back write_item(x)
end
set values to parallel.map([1, 2], work)
"#;
    let reduce_callback = r#"
set combine to to (a, b)
    files.write("/tmp/unused-phase190", to_text(b))
    give back a + b
end
set total to parallel.reduce([1, 2, 3], combine, 0)
"#;
    let cases = [
        ("parallel for each body", direct_loop),
        ("inline parallel.map callback", inline_map),
        ("aliased import in callback", aliased_import),
        ("named helper chain", named_helper),
        ("parallel.reduce callback", reduce_callback),
    ];
    for (label, source) in cases {
        let program = parse(source).expect("case should parse before analysis");
        let error = redblue::analyzer::analyze(&program)
            .map_err(|error| error.to_string())
            .expect_err("the analyzer must refuse effectful stdlib calls in parallel work");
        assert!(
            error.contains("effectful function"),
            "{label} must be rejected for calling an effectful function, got: {error}"
        );
    }
}

#[test]
fn edge_parallel_named_heavy_side_effecting_callback_rejected_before_any_write() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    let tag = SERIAL.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rb-phase190-effect-{}-{tag}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let path_text = path.to_string_lossy().replace('\\', "/");
    let source = format!(
        r#"
set work to to (x)
    files.write("{path_text}", to_text(x))
    set n to 0
    repeat 2000 times
        set n to n + 1
    end
    give back x
end
set values to parallel.map([1, 2, 3], work)
"#
    );

    let program = parse(&source).expect("source should parse");
    let analyzed = redblue::analyzer::analyze(&program)
        .expect_err("a named heavy side-effecting callback must fail analysis")
        .to_string();
    assert!(
        analyzed.contains("effectful function 'work'"),
        "the analyzer must name the effectful callback, got: {analyzed}"
    );
    let source_error = redblue::run_source_in(&source, std::path::Path::new("."))
        .expect_err("the tree-walking pipeline must refuse the effectful callback")
        .to_string();
    assert!(
        source_error.contains("effectful function 'work'"),
        "unexpected tree-walking pipeline error: {source_error}"
    );
    let compiled_error = redblue::compile_source(&source)
        .expect_err("the bytecode pipeline must refuse the effectful callback")
        .to_string();
    assert!(
        compiled_error.contains("effectful function 'work'"),
        "unexpected bytecode pipeline error: {compiled_error}"
    );
    assert!(
        !path.exists(),
        "analysis must refuse the program before a speculative or replayed item can write"
    );
}

#[test]
fn edge_parallel_nested_map_inside_reduce_fold_refunds_incomplete_inner_chunk() {
    let items: Vec<String> = (0..65).map(|number| number.to_string()).collect();
    let source = format!(
        r#"
set big to text.pad("x", 1000000, "x") + text.pad("x", 1000000, "x") + text.pad("x", 500000, "x")
set inner_work to to (x)
    if x is 1 then
        say big
        set n to 0
        repeat 4000 times
            set n to n + 1
        end
    end
    give back x
end
set combine to to (a, b)
    if b is 64 then
        set inner to parallel.map([1, 2, 3], inner_work)
        give back a + b + length(inner)
    end
    give back a + b
end
set total to parallel.reduce([{}], combine, 0)
say to_text(total)
"#,
        items.join(", ")
    );
    let ((walked, walked_output), (vmmed, vmmed_output)) =
        both_with_limits(&source, 100_000, 20_000);
    assert_eq!(
        walked,
        Ok(()),
        "tree-walking engine must refund an incomplete nested chunk inside a reduce fold"
    );
    assert_eq!(vmmed, walked, "bytecode engine must agree");
    assert_eq!(walked_output, vmmed_output);
    assert_eq!(walked_output.len(), 2, "expected the big line and total");
    assert_eq!(walked_output[0].len(), 2_500_000);
    assert!(walked_output[0].bytes().all(|byte| byte == b'x'));
    assert_eq!(walked_output[1], "2083");
}

#[test]
fn edge_parallel_effectful_callback_binding_is_rejected_by_analyzer() {
    let source = r#"
set callback to to (x)
    files.write("/tmp/unused-phase190-resume", to_text(x))
    give back x
end
set values to parallel.map([1, 2], callback)
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("a callback binding that writes a file must fail analysis");
    let message = error.to_string();
    assert!(
        message.contains("effectful function 'callback'"),
        "the analyzer must name the effectful callback binding, got: {message}"
    );
}

#[test]
fn edge_parallel_for_each_effectful_helper_is_refused_while_pure_helper_is_allowed() {
    let effectful = r#"
to write_item(x)
    files.write("/tmp/unused-phase190-resume", to_text(x))
    give back x
end
parallel for each x in [1, 2]
    say to_text(write_item(x))
end
"#;
    let program = parse(effectful).expect("effectful source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("a helper that writes a file must fail analysis inside a parallel loop");
    assert!(
        error
            .to_string()
            .contains("effectful function 'write_item'"),
        "the analyzer must name the effectful helper, got: {error}"
    );

    let pure = r#"
to double(x)
    give back x + x
end
parallel for each x in [1, 2]
    say to_text(double(x))
end
"#;
    let pure_program = parse(pure).expect("pure source should parse before analysis");
    redblue::analyzer::analyze(&pure_program)
        .expect("a pure helper must stay allowed inside a parallel loop");
}

#[test]
fn edge_parallel_for_each_method_effectful_helper_is_rejected_by_analyzer() {
    let source = r#"
to record_item(x)
    files.append("/tmp/unused-phase190-resume", to_text(x))
    give back x
end
parallel.for_each([1, 2], record_item)
"#;
    let program = parse(source).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("parallel.for_each must refuse an effectful named callback");
    let message = error.to_string();
    assert!(
        message.contains("effectful function 'record_item'"),
        "the analyzer must name the effectful callback, got: {message}"
    );
}

#[test]
fn edge_parallel_effectful_object_method_is_rejected_before_any_write() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    let tag = SERIAL.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rb-phase190-method-effect-{}-{tag}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let path_text = path.to_string_lossy().replace('\\', "/");

    let direct_body = format!(
        r#"
object helper
    to can write_cache(x)
        files.write("{path_text}", to_text(x))
        give back x
    end
    to can pure_double(x)
        give back x + x
    end
end
parallel for each x in [1, 2]
    say to_text(helper.pure_double(x))
    say to_text(helper.write_cache(x))
end
"#
    );
    let callback_chain = format!(
        r#"
object helper
    to can write_cache(x)
        files.write("{path_text}", to_text(x))
        give back x
    end
    to can write_via_this(x)
        give back this.write_cache(x)
    end
end
set values to parallel.map([1, 2], to (x)
    give back helper.write_via_this(x)
end)
"#
    );

    for (label, source) in [
        ("parallel for each body", &direct_body),
        ("parallel.map callback through this", &callback_chain),
    ] {
        let program = parse(source).expect("source should parse before analysis");
        let analyzed = redblue::analyzer::analyze(&program)
            .expect_err("an effectful object method in parallel work must fail analysis")
            .to_string();
        assert!(
            analyzed.contains("effectful function 'helper."),
            "{label}: analyzer must name the effectful object method, got: {analyzed}"
        );
        let source_error = redblue::run_source_in(source, std::path::Path::new("."))
            .expect_err("the tree-walking pipeline must refuse the effectful object method")
            .to_string();
        assert!(
            source_error.contains("effectful function 'helper."),
            "{label}: unexpected tree-walking pipeline error: {source_error}"
        );
        let compiled_error = redblue::compile_source(source)
            .expect_err("the bytecode pipeline must refuse the effectful object method")
            .to_string();
        assert!(
            compiled_error.contains("effectful function 'helper."),
            "{label}: unexpected bytecode pipeline error: {compiled_error}"
        );
    }
    assert!(
        !path.exists(),
        "analysis must refuse the effectful object method before any speculative or replayed write"
    );

    let pure_method = r#"
object helper
    to can double(x)
        give back x + x
    end
end
parallel for each x in [1, 2]
    say to_text(helper.double(x))
end
"#;
    let pure_program = parse(pure_method).expect("pure method source should parse");
    redblue::analyzer::analyze(&pure_program)
        .expect("a pure object method must stay allowed inside a parallel loop");
    assert_eq!(both_output(pure_method), vec!["2", "4"]);
}

#[test]
fn edge_parallel_local_binder_shadows_effectful_helper_and_callback_name() {
    let shadow_helper = r#"
to write_item(x)
    files.write("/tmp/unused-phase190-shadow", to_text(x))
    give back x
end
parallel for each write_item in [1, 2]
    say to_text(write_item)
end
"#;
    let program = parse(shadow_helper).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("a loop binder shadowing an effectful helper name must be allowed");
    assert_eq!(both_output(shadow_helper), vec!["1", "2"]);

    let shadow_parameter = r#"
to write_item(x)
    files.write("/tmp/unused-phase190-shadow", to_text(x))
    give back x
end
set values to parallel.map([3, 4], to (write_item)
    give back write_item + 1
end)
say to_text(values[0])
say to_text(values[1])
"#;
    let program = parse(shadow_parameter).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("a callback parameter shadowing an effectful helper name must be allowed");
    assert_eq!(both_output(shadow_parameter), vec!["4", "5"]);

    let shadow_data_binding = r#"
parallel for each item in [1, 2]
    set result to item
    say to_text(result)
end
to writer()
    set result to files.write("/tmp/unused-phase190-shadow", "x")
    give back result
end
"#;
    let program = parse(shadow_data_binding).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("a data binding initialized by an effectful call is not an effectful callable");
    assert_eq!(both_output(shadow_data_binding), vec!["1", "2"]);

    let shadow_pure_callback_binding = r#"
to writer_with_same_name()
    set callback to to (x)
        files.write("/tmp/unused-phase190-shadow", to_text(x))
        give back x
    end
    give back callback
end
to runner()
    set callback to to (x)
        give back x + 1
    end
    set values to parallel.map([3, 4], callback)
    say to_text(values[0])
    say to_text(values[1])
end
runner()
"#;
    let program = parse(shadow_pure_callback_binding).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program).expect(
        "a pure local callback binding must not inherit the effect of another scope's binding with the same name",
    );
    assert_eq!(both_output(shadow_pure_callback_binding), vec!["4", "5"]);
}

#[test]
fn edge_parallel_session_preserves_effectful_callback_across_lines() {
    let mut analyzer = redblue::analyzer::Analyzer::new();
    let first = parse(
        r#"
set w to to (x)
    files.write("/tmp/unused-phase190-session", to_text(x))
    give back x
end
"#,
    )
    .expect("first line should parse");
    analyzer
        .analyze(&first)
        .expect("the line that binds the effectful callback is well formed");

    let second = parse("set values to parallel.map([1, 2], w)\n").expect("second line parses");
    let error = analyzer
        .analyze(&second)
        .expect_err("a callback bound on an earlier session line must stay effectful")
        .to_string();
    assert!(
        error.contains("effectful function 'w'"),
        "the session analyzer must name the effectful callback, got: {error}"
    );
}

#[test]
fn edge_parallel_pure_recursive_helper_with_effectful_name_collision_is_allowed() {
    let source = r#"
module Pure
    to helper(n)
        if n is greater than 0 then
            give back helper(n - 1)
        end
        give back 0
    end
    to work()
        parallel for each x in [1, 2]
            say to_text(helper(x))
        end
        give back 0
    end
    export all
end
module Noisy
    to helper()
        files.write("/tmp/unused-phase190-recursive", "x")
        give back 0
    end
    export all
end
"#;
    let program = parse(source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program).expect(
        "a pure recursive helper must not inherit the effect of a same-named function in another module",
    );
}

#[test]
fn edge_parallel_data_alias_with_effectful_function_name_collision_is_allowed() {
    let source = r#"
module Noise
    to f()
        files.write("/tmp/unused-phase190-data-alias", "x")
        give back 0
    end
    export all
end
set f to 42
set g to f
parallel for each x in [1, 2]
    say to_text(g + x)
end
"#;
    let program = parse(source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program).expect(
        "a data alias of a plain variable must not inherit the effect of a same-named function elsewhere",
    );
    assert_eq!(both_output(source), vec!["43", "44"]);
}

fn module_test_root(label: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    let tag = SERIAL.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "rb-phase190-module-{}-{}-{tag}",
        std::process::id(),
        label
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("modules")).expect("module directory should be creatable");
    root
}

#[test]
fn edge_parallel_imported_module_function_and_object_chain_are_refused() {
    let root = module_test_root("functions");
    std::fs::write(
        root.join("modules").join("Effectful.rb"),
        r#"
module Effectful
    object helper
        to can write_cache(x)
            files.write("/tmp/unused-phase190-imported-obj", to_text(x))
            give back x
        end
    end
    to write_item(x)
        files.write("/tmp/unused-phase190-imported", to_text(x))
        give back x
    end
    to nested_write(x)
        give back write_item(x)
    end
    to pure_double(x)
        give back x * x
    end
    to object_write(x)
        give back helper.write_cache(x)
    end
    export all
end
"#,
    )
    .expect("module file should be writable");

    let effectful_cases = [
        (
            "direct member call",
            r#"
import Effectful
parallel for each x in [1, 2]
    say to_text(Effectful.write_item(x))
end
"#,
            "Effectful.write_item",
        ),
        (
            "aliased direct member call",
            r#"
import Effectful as E
set values to parallel.map([1, 2], to (x)
    give back E.write_item(x)
end)
"#,
            "Effectful.write_item",
        ),
        (
            "transitive module helper call",
            r#"
import Effectful
parallel.for_each([1, 2], to (x)
    say to_text(Effectful.nested_write(x))
end)
"#,
            "Effectful.nested_write",
        ),
        (
            "imported module helper calling an object method",
            r#"
import Effectful
parallel for each x in [1, 2]
    say to_text(Effectful.object_write(x))
end
"#,
            "Effectful.object_write",
        ),
    ];
    for (label, source, expected) in effectful_cases {
        let program = parse(source).expect("source should parse before analysis");
        let error = redblue::analyzer::analyze_in(&program, &root)
            .expect_err("an effectful imported module member must be refused in parallel work")
            .to_string();
        assert!(
            error.contains(&format!("effectful function '{expected}'")),
            "{label}: expected '{expected}' refusal, got: {error}"
        );
    }

    let pure_source = r#"
import Effectful
parallel for each x in [1, 2]
    say to_text(Effectful.pure_double(x))
end
"#;
    let pure_program = parse(pure_source).expect("pure source should parse");
    redblue::analyzer::analyze_in(&pure_program, &root)
        .expect("a pure imported module member must stay allowed in parallel work");
}

#[test]
fn edge_parallel_imported_module_flat_callable_binding_is_refused() {
    let root = module_test_root("flat");
    std::fs::write(
        root.join("modules").join("Flat.rb"),
        r#"
set callback to to (x)
    files.write("/tmp/unused-phase190-imported-flat", to_text(x))
    give back x
end
set pure_callback to to (x)
    give back x + 1
end
set data to 7
"#,
    )
    .expect("module file should be writable");

    let effectful = r#"
import Flat
parallel for each x in [1, 2]
    say to_text(callback(x))
end
"#;
    let program = parse(effectful).expect("effectful source should parse");
    let error = redblue::analyzer::analyze_in(&program, &root)
        .expect_err("an effectful imported flat callback must be refused in parallel work")
        .to_string();
    assert!(
        error.contains("effectful function 'callback'"),
        "the analyzer must name the imported flat callback, got: {error}"
    );

    let pure = r#"
import Flat
parallel for each x in [1, 2]
    say to_text(pure_callback(x))
    say to_text(data + x)
end
"#;
    let pure_program = parse(pure).expect("pure source should parse");
    redblue::analyzer::analyze_in(&pure_program, &root)
        .expect("pure imported flat callables and data bindings must stay allowed");
}

#[test]
fn edge_parallel_cancelled_item_stops_ordered_merge() {
    // The collection's single shared fiber parks on `channel.receive`; a
    // sibling in the enclosing `parallel.run` fails after the handshake,
    // cancelling the scope token the fiber inherited. The first item therefore
    // ends with a cancellation error, and the ordered merge must stop there:
    // later chunks must not contribute output, results or admitted steps.
    let source = r#"
set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  set out to parallel.map([1, 2, 3, 4], to (x)
    say "item " + to_text(x)
    give back fiber.resume(f)
  end)
  say "after map"
  give back "done"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error
  say "caught"
end
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(source);
    walked.expect("the outer try catches the cancelled collection's failure");
    vmmed.expect("the bytecode outer try catches the cancelled collection's failure");
    assert_eq!(
        walked_output, vmmed_output,
        "both engines must stop the ordered merge at the cancelled item"
    );
    assert_eq!(
        walked_output,
        vec!["item 1".to_string(), "caught".to_string()],
        "only the cancelled item's admitted prefix and the caught marker may print"
    );
}

#[test]
fn edge_parallel_cancellation_stops_ordered_merge() {
    // 70 items span multiple chunks (the partition caps at 64 chunks), so the
    // cancelled first item lives in chunk 0 while later chunks hold the rest.
    // A sibling in the enclosing `parallel.run` cancels the scope while the
    // multi-chunk map is in flight. The ordered merge must stop at the
    // cancelled item, expose only its admitted output prefix, and return the
    // cancellation error to the caller on both engines.
    let items: Vec<String> = (1..=70).map(|number| number.to_string()).collect();
    let source = format!(
        r#"
set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  try
    set out to parallel.map([{items}], to (x)
      say "item " + to_text(x)
      if x is 1 then
        give back fiber.resume(f)
      end
      give back x
    end)
  catch error of Runtime problem
    say "map error: " + problem.message
    give back "stopped"
  end
  give back "finished"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error of Runtime problem
  say "outer error: " + problem.message
end
"#,
        items = items.join(", ")
    );
    let ((walked, walked_output), (vmmed, vmmed_output)) = both_outcome(&source);
    walked.expect("the outer try catches the cancelled collection's failure");
    vmmed.expect("the bytecode outer try catches the cancelled collection's failure");
    assert_eq!(
        walked_output, vmmed_output,
        "both engines must stop the multi-chunk ordered merge at the cancelled item"
    );
    assert_eq!(
        walked_output,
        vec![
            "item 1".to_string(),
            "map error: channel.receive: cancelled because another task failed".to_string(),
            "outer error: Division by zero".to_string(),
        ],
        "only the cancelled item's admitted prefix, its cancellation error, and the outer failure may print"
    );
}

#[test]
fn edge_parallel_aliasing_effectful_callable_is_not_itself_refused() {
    let alias_only = r#"
to helper(x)
    files.write("/tmp/unused-phase190-alias", to_text(x))
    give back x
end
parallel for each x in [1, 2]
    set f to helper
    say to_text(x)
end
"#;
    let program = parse(alias_only).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program)
        .expect("aliasing an effectful callable without calling it must be allowed");
    assert_eq!(both_output(alias_only), vec!["1", "2"]);

    let alias_called = r#"
to helper(x)
    files.write("/tmp/unused-phase190-alias", to_text(x))
    give back x
end
parallel for each x in [1, 2]
    set f to helper
    say to_text(f(x))
end
"#;
    let program = parse(alias_called).expect("source should parse before analysis");
    let error = redblue::analyzer::analyze(&program)
        .expect_err("calling an alias of an effectful callable must be refused");
    assert!(
        error.to_string().contains("effectful function 'f'"),
        "the analyzer must name the effectful alias when it is called, got: {error}"
    );
}

#[test]
fn edge_parallel_effectful_callable_passed_to_user_helper_is_refused() {
    let direct = r#"
to apply(f, x)
    give back f(x)
end
to helper(x)
    files.write("/tmp/unused-phase190-helper-escape", to_text(x))
    give back x
end
parallel for each x in [1, 2]
    say to_text(apply(helper, x))
end
"#;
    let callback_nested = r#"
to apply(f, x)
    give back f(x)
end
to helper(x)
    files.write("/tmp/unused-phase190-helper-escape", to_text(x))
    give back x
end
set values to parallel.map([1, 2], to (x)
    give back apply(helper, x)
end)
"#;
    let method = r#"
object runner
    to can apply(f, x)
        give back f(x)
    end
end
to helper(x)
    files.write("/tmp/unused-phase190-helper-escape", to_text(x))
    give back x
end
parallel for each x in [1, 2]
    say to_text(runner.apply(helper, x))
end
"#;
    for (label, source) in [
        ("direct helper call", direct),
        ("nested map callback", callback_nested),
        ("object method call", method),
    ] {
        let program = parse(source).expect("case should parse before analysis");
        let error = redblue::analyzer::analyze(&program)
            .map_err(|error| error.to_string())
            .expect_err("an effectful callable passed to a user helper must be refused");
        assert!(
            error.contains("effectful function 'helper'"),
            "{label}: the analyzer must name the escaped effectful callable, got: {error}"
        );
    }

    let pure_alias = r#"
to apply(f, x)
    give back f(x)
end
to double(x)
    give back x + x
end
parallel for each x in [1, 2]
    set local to double
    say to_text(apply(local, x))
end
"#;
    let program = parse(pure_alias).expect("pure alias source should parse");
    redblue::analyzer::analyze(&program)
        .expect("a tracked pure local alias passed to a helper must stay allowed");
    assert_eq!(both_output(pure_alias), vec!["2", "4"]);
}

#[test]
fn edge_parallel_forward_pure_helper_not_tainted_by_effectful_module_namesake() {
    let source = r#"
module Noise
    to double(x)
        files.write("/tmp/unused-phase190-namesake", to_text(x))
        give back x
    end
    export all
end
to caller()
    parallel for each x in [1, 2]
        say to_text(double(x))
    end
end
set double to to (x)
    give back x + x
end
caller()
"#;
    let program = parse(source).expect("source should parse before analysis");
    redblue::analyzer::analyze(&program).expect(
        "a forward pure helper must not inherit the effect of a same-named function in another module",
    );
    assert_eq!(both_output(source), vec!["2", "4"]);
}
