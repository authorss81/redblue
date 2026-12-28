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
