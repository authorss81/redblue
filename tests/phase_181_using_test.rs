//! Phase 181 — block-scoped deterministic cleanup with
//! `using <expr> as <name> then ... end`.
//!
//! A `using` block binds its resource to a name that is only live for the body,
//! and runs the resource's zero-argument `close` function on every way out of
//! the block: normal completion, an early `give back`, a loop exit, and a
//! runtime failure. Nested blocks close in LIFO order, and a failing close
//! replaces whatever was unwinding.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use redblue::bytecode::vm::BytecodeVm;
use redblue::repl::{introspect, weight};
use redblue::testing::TestHarness;
use redblue::{compile_source, run_isolated, Error, FunctionBody, FunctionValue, Value};

#[derive(Debug)]
struct Outcome {
    output: Vec<String>,
    result: Result<Value, Error>,
}

fn tree(source: &str) -> Outcome {
    let tokens = match redblue::lexer::Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => {
            return Outcome {
                output: Vec::new(),
                result: Err(error),
            }
        }
    };
    let program = match redblue::parser::parse(tokens) {
        Ok(program) => program,
        Err(error) => {
            return Outcome {
                output: Vec::new(),
                result: Err(error),
            }
        }
    };
    if let Err(error) = redblue::analyzer::analyze(&program) {
        return Outcome {
            output: Vec::new(),
            result: Err(error),
        };
    }
    let (mut vm, result) = run_isolated(&program);
    Outcome {
        output: vm.take_output(),
        result,
    }
}

fn compiled(source: &str) -> Outcome {
    let chunk = match compile_source(source) {
        Ok(chunk) => chunk,
        Err(error) => {
            return Outcome {
                output: Vec::new(),
                result: Err(error),
            }
        }
    };
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    Outcome {
        output: vm.take_output(),
        result,
    }
}

fn parse_program(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

fn agrees(a: &Outcome, b: &Outcome) -> bool {
    if a.output != b.output {
        return false;
    }
    match (&a.result, &b.result) {
        (Ok(x), Ok(y)) => x == y,
        (Err(x), Err(y)) => {
            x.label() == y.label()
                && x.message() == y.message()
                && x.span().map(|span| span.line) == y.span().map(|span| span.line)
        }
        _ => false,
    }
}

#[track_caller]
fn both(source: &str) -> Outcome {
    let walked = tree(source);
    let compiled = compiled(source);
    assert!(
        agrees(&walked, &compiled),
        "the two engines disagree on:\n{source}\n  tree-walking: {walked:?}\n  bytecode:     {compiled:?}"
    );
    walked
}

#[track_caller]
fn both_ok(source: &str) -> (Vec<String>, Value) {
    let outcome = both(source);
    let value = outcome
        .result
        .unwrap_or_else(|error| panic!("refused:\n{source}\n{error:?}"));
    (outcome.output, value)
}

#[track_caller]
fn both_fail(source: &str) -> Error {
    match both(source).result {
        Ok(value) => panic!("the program should have failed, got {value:?}:\n{source}"),
        Err(error) => error,
    }
}

#[test]
fn using_closes_the_resource_when_the_block_finishes_normally() {
    let (output, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r then\n\
             say \"body\"\n\
         end\n",
    );
    assert_eq!(output, vec!["body", "closed"]);

    let (empty, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r then\n\
         end\n",
    );
    assert_eq!(empty, vec!["closed"]);
}

#[test]
fn using_closes_the_resource_before_an_early_give_back() {
    let (output, _) = both_ok(
        "to run()\n\
             set resource to {close: to () say \"closed\" end}\n\
             using resource as r then\n\
                 say \"body\"\n\
                 give back 7\n\
                 say \"unreachable\"\n\
             end\n\
             say \"after\"\n\
             give back 0\n\
         end\n\
         say run()\n",
    );
    assert_eq!(output, vec!["body", "closed", "7"]);
}

#[test]
fn using_closes_the_resource_when_the_body_fails() {
    let (output, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         try\n\
             using resource as r then\n\
                 say \"before\"\n\
                 say 1 / 0\n\
                 say \"unreachable\"\n\
             end\n\
         catch error\n\
             say \"caught\"\n\
         end\n",
    );
    assert_eq!(output, vec!["before", "closed", "caught"]);
}

#[test]
fn using_closes_the_resource_when_a_loop_exits_early() {
    let (output, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         for each n in [1, 2, 3]\n\
             using resource as r then\n\
                 say n\n\
                 if n is 2 then\n\
                     break\n\
                 end\n\
             end\n\
         end\n",
    );
    assert_eq!(output, vec!["1", "closed", "2", "closed"]);
}

#[test]
fn edge_nested_using_blocks_close_in_lifo_order() {
    let (output, _) = both_ok(
        "set outer to {close: to () say \"outer\" end}\n\
         set inner to {close: to () say \"inner\" end}\n\
         using outer as a then\n\
             using inner as b then\n\
                 say \"body\"\n\
             end\n\
             say \"middle\"\n\
         end\n",
    );
    assert_eq!(output, vec!["body", "inner", "middle", "outer"]);

    let (unwound, _) = both_ok(
        "set outer to {close: to () say \"outer\" end}\n\
         set inner to {close: to () say \"inner\" end}\n\
         try\n\
             using outer as a then\n\
                 using inner as b then\n\
                     say \"body\"\n\
                     say 1 / 0\n\
                 end\n\
             end\n\
         catch error\n\
             say \"caught\"\n\
         end\n",
    );
    assert_eq!(unwound, vec!["body", "inner", "outer", "caught"]);
}

#[test]
fn edge_close_failure_replaces_the_unwinding_failure() {
    let (output, _) = both_ok(
        "to close_badly()\n\
             say \"closing\"\n\
             say 1 / 0\n\
         end\n\
         set resource to {close: close_badly}\n\
         try\n\
             using resource as r then\n\
                 say \"body\"\n\
                 set values to [1]\n\
                 say values at 5\n\
             end\n\
         catch error of Runtime problem\n\
             say problem.message\n\
         end\n",
    );
    assert_eq!(
        output.len(),
        3,
        "body, closing, and the caught failure: {output:?}"
    );
    assert_eq!(&output[..2], ["body", "closing"]);
    assert_eq!(output[2], "Division by zero");
}

#[test]
fn edge_close_failure_on_normal_exit_is_propagated() {
    let outcome = both(
        "to close_badly()\n\
             say \"closing\"\n\
             give back 1 / 0\n\
         end\n\
         set resource to {close: close_badly}\n\
         using resource as r then\n\
             say \"body\"\n\
         end\n\
         say \"unreachable\"\n",
    );
    assert_eq!(outcome.output, vec!["body", "closing"]);
    let error = outcome
        .result
        .expect_err("a failing close must fail the statement");
    assert_eq!(error.label(), "RuntimeError");
    assert_eq!(error.message(), "Division by zero");
}

#[test]
fn edge_using_refuses_a_resource_without_a_callable_close() {
    for (source, expected) in [
        (
            "using {label: \"no close\"} as r then\n\
                 say \"body\"\n\
             end\n",
            "Resource has no 'close' function",
        ),
        (
            "using {close: 5} as r then\n\
                 say \"body\"\n\
             end\n",
            "Resource has no 'close' function",
        ),
        (
            "using nothing as r then\n\
                 say \"body\"\n\
             end\n",
            "Cannot access property on non-object",
        ),
    ] {
        let error = both_fail(source);
        assert_eq!(error.label(), "RuntimeError");
        assert_eq!(error.message(), expected, "for source:\n{source}");
    }
}

#[test]
fn edge_close_failure_replaces_an_early_give_back() {
    let (output, _) = both_ok(
        "to close_badly()\n\
             say \"closing\"\n\
             give back 1 / 0\n\
         end\n\
         to run()\n\
             set resource to {close: close_badly}\n\
             using resource as r then\n\
                 say \"body\"\n\
                 give back 7\n\
             end\n\
             give back 0\n\
         end\n\
         try\n\
             say run()\n\
         catch error of Runtime problem\n\
             say problem.message\n\
         end\n",
    );
    assert_eq!(output, vec!["body", "closing", "Division by zero"]);
}

#[test]
fn edge_using_missing_then_is_a_parser_error_naming_the_token() {
    let error = both_fail(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r\n\
         say \"body\"\n",
    );
    match &error {
        Error::Parser(message, _) => {
            assert!(
                message.contains("'then'"),
                "the refusal must name the missing keyword, got: {message}"
            );
            assert!(
                message.contains("'say'"),
                "the refusal must name the offending token, got: {message}"
            );
        }
        other => panic!("missing `then` must be a ParserError, got: {other:?}"),
    }
}

#[test]
fn edge_using_missing_end_is_a_parser_error_naming_the_keyword() {
    let error = both_fail(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r then\n\
             say \"body\"\n",
    );
    match &error {
        Error::Parser(message, _) => {
            assert!(
                message.contains("'end'"),
                "the refusal must name the missing keyword, got: {message}"
            );
            assert!(
                message.contains("end of input"),
                "the refusal must say the input ended where `end` was owed, got: {message}"
            );
        }
        other => panic!("missing `end` must be a ParserError, got: {other:?}"),
    }
}

#[test]
fn using_resource_name_is_scoped_to_the_body() {
    let error = both_fail(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r then\n\
             say \"inside\"\n\
         end\n\
         say r\n",
    );
    assert_eq!(error.label(), "AnalyzerError");
    assert!(
        error.message().contains("'r'"),
        "the refusal must name the out-of-scope resource, got: {}",
        error.message()
    );
}

#[test]
fn using_closes_the_original_resource_when_the_body_reassigns_the_name() {
    let (output, _) = both_ok(
        "set original to {close: to () say \"original\" end}\n\
         set other to {close: to () say \"other\" end}\n\
         using original as r then\n\
             set r to other\n\
             say \"body\"\n\
         end\n",
    );
    assert_eq!(output, vec!["body", "original"]);

    for replacement in ["nothing", "{close: 5}"] {
        let source = format!(
            "set original to {{close: to () say \"original\" end}}\n\
             using original as r then\n\
                 set r to {replacement}\n\
                 say \"body\"\n\
             end\n"
        );
        let (output, _) = both_ok(&source);
        assert_eq!(
            output,
            vec!["body", "original"],
            "reassigning r to {replacement} must still close the original resource"
        );
    }
}

#[test]
fn edge_using_scope_does_not_leak_after_abrupt_exits() {
    let (output, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         for each n in [1, 2, 3, 4, 5]\n\
             using resource as r then\n\
                 if n is 3 then\n\
                     break\n\
                 end\n\
             end\n\
         end\n\
         set r to 42\n\
         say r\n",
    );
    assert_eq!(
        output,
        vec!["closed", "closed", "closed", "42"],
        "a break out of using must not leave a stale r binding"
    );

    let (skipped, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         for each n in [1, 2, 3]\n\
             using resource as r then\n\
                 if n is 2 then\n\
                     skip\n\
                 end\n\
             end\n\
         end\n\
         set r to 41\n\
         say r\n",
    );
    assert_eq!(skipped, vec!["closed", "closed", "closed", "41"]);

    let (caught, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         try\n\
             using resource as r then\n\
                 say 1 / 0\n\
             end\n\
         catch error\n\
             set r to 43\n\
             say r\n\
         end\n",
    );
    assert_eq!(caught, vec!["closed", "43"]);

    let repeated = "set resource to {close: to () say \"closed\" end}\n\
         for each n in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]\n\
             using resource as r then\n\
                 set seen to r\n\
             end\n\
         end\n\
         set r to 99\n\
         say r\n";
    let (repeated_output, _) = both_ok(repeated);
    assert_eq!(
        repeated_output.len(),
        11,
        "ten closes and the reused r: {repeated_output:?}"
    );
    assert!(
        repeated_output[..10].iter().all(|line| line == "closed"),
        "each of the ten iterations must close its resource: {repeated_output:?}"
    );
    assert_eq!(repeated_output[10], "99");
}

#[test]
fn edge_using_newline_before_as_is_not_a_using_statement() {
    let error = both_fail(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource\n\
         as r then\n\
             say \"body\"\n\
         end\n",
    );
    assert!(
        matches!(error, Error::Parser(_, _)),
        "a newline before `as` must not enter the `using` parser, got: {error:?}"
    );
}

#[test]
fn using_accepts_a_newline_between_the_name_and_then() {
    let (output, _) = both_ok(
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r\n\
         then\n\
             say \"body\"\n\
         end\n",
    );
    assert_eq!(output, vec!["body", "closed"]);
}

#[test]
fn edge_using_missing_as_is_a_parser_error_naming_the_keyword() {
    for source in [
        "set resource to {close: to () say \"closed\" end}\n\
         using resource r then\n\
             say \"body\"\n\
         end\n",
        "set resource to {close: to () say \"closed\" end}\n\
         using resource then\n\
             say \"body\"\n\
         end\n",
    ] {
        let error = both_fail(source);
        match &error {
            Error::Parser(message, _) => {
                assert!(
                    message.contains("'as'"),
                    "the refusal must name the missing keyword, got: {message}"
                );
                assert!(
                    message.contains("'r'") || message.contains("'then'"),
                    "the refusal must name the offending token, got: {message}"
                );
            }
            other => panic!("missing `as` must be a ParserError, got: {other:?}"),
        }
    }
}

#[test]
fn using_formats_idempotently_and_round_trips_nested_and_expression_resources() {
    let source = "\
to make_resource()
    give back {close: to () say \"closed\" end}
end
using make_resource() as outer then
    using {close: to () say \"inner\" end} as inner then
        say \"body\"
    end
end
";
    let once = redblue::formatter::format(source).expect("first format must succeed");
    let twice = redblue::formatter::format(&once).expect("second format must succeed");
    assert_eq!(once, twice, "formatting `using` must be idempotent");
    assert!(
        once.contains("using make_resource() as outer then"),
        "a call resource must survive formatting:\n{once}"
    );
    assert!(
        once.contains("using {close: to ()") && once.contains("as inner then"),
        "a literal resource must survive formatting:\n{once}"
    );

    let program = parse_program(&once);
    let nested = program
        .statements
        .iter()
        .any(|stmt| matches!(stmt.statement, redblue::parser::Statement::Using { .. }));
    assert!(
        nested,
        "formatted source must re-parse as a `using` statement"
    );

    let (output, _) = both_ok(&once);
    assert_eq!(output, vec!["body", "inner", "closed"]);
}

#[test]
fn using_is_walked_by_the_bundler() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase-181-bundle");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("scratch modules dir should be creatable");
    fs::write(
        dir.join("modules/Helper.rb"),
        "module Helper\n\
             to value()\n\
                 give back 41\n\
             end\n\
             export all\n\
         end\n",
    )
    .expect("module should be writable");
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "set resource to {close: to () say \"closed\" end}\n\
         using resource as r then\n\
             import Helper\n\
             say Helper.value()\n\
         end\n",
    )
    .expect("entry should be writable");

    let bundled =
        redblue::bundle::bundle_source(&entry).expect("the using block should bundle cleanly");
    assert!(
        bundled.contains("module Helper"),
        "the import inside `using` must be inlined:\n{bundled}"
    );
    assert!(
        bundled.contains("using resource as r then"),
        "the block itself must survive bundling:\n{bundled}"
    );
    let (output, _) = both_ok(&bundled);
    assert_eq!(output, vec!["41", "closed"]);
}

#[test]
fn using_coverage_measures_the_block_body() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase-181-coverage");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch coverage dir should be creatable");
    let path = dir.join("using_coverage.rb");
    fs::write(
        &path,
        "test \"using body is covered\"\n\
             set resource to {close: to () say \"closed\" end}\n\
             using resource as r then\n\
                 set seen to 1\n\
                 expect seen to be 1\n\
             end\n\
         end\n",
    )
    .expect("coverage fixture should be writable");

    let mut harness = TestHarness::new();
    harness.enable_coverage();
    harness
        .run_file(&path)
        .expect("coverage harness should read the file");
    let results = harness.results();
    assert_eq!(results.passed, 1, "the using fixture test passes");
    assert_eq!(results.failed, 0);
    let reports = harness.coverage_reports();
    assert_eq!(reports.len(), 1, "one coverage report for the file");
    let report = &reports[0];
    assert_eq!(
        report.covered_lines,
        report.executable_lines,
        "the using line and its body must be reported covered, uncovered: {:?}",
        report.uncovered_lines()
    );
    assert!(
        !report.uncovered_lines().contains(&4),
        "the statement inside the using body must be executable and covered"
    );
}

#[test]
fn using_repl_introspection_and_weight_walk_the_block() {
    let program = parse_program(
        "using open_resource() as resource_name then\n\
             consume(resource_name)\n\
         end\n",
    );

    let calls: Vec<String> = introspect::calls_in_body(&program.statements)
        .into_iter()
        .map(|call| call.member)
        .collect();
    assert_eq!(
        calls,
        vec!["open_resource", "consume"],
        "the resource expression and body calls must be found in source order"
    );

    let refusal =
        introspect::expression_of(&program).expect_err("a `using` statement is not an expression");
    assert!(
        refusal.contains("`using`"),
        "the refusal must name the using statement, got: {refusal}"
    );

    let empty = Value::Function(Box::new(FunctionValue::new(
        "f".to_string(),
        Vec::new(),
        FunctionBody::Statements(Arc::new(Vec::new())),
        Arc::new(Vec::new()),
    )));
    let with_using = Value::Function(Box::new(FunctionValue::new(
        "f".to_string(),
        Vec::new(),
        FunctionBody::Statements(Arc::new(program.statements)),
        Arc::new(Vec::new()),
    )));
    let bytes = weight::value_bytes(&with_using);
    assert!(
        bytes > weight::value_bytes(&empty),
        "the using statement adds weight"
    );
    assert!(
        bytes >= "open_resource".len() + "resource_name".len() + "consume".len(),
        "the resource call, binding name and body call are all counted: {bytes}"
    );
}

#[test]
fn edge_close_failure_in_loop_reuses_the_resource_name() {
    let source = "to close_badly()\n\
             say \"closing\"\n\
             give back 1 / 0\n\
         end\n\
         set good to {close: to () say \"good\" end}\n\
         for each n in [1, 2, 3]\n\
             try\n\
                 using {close: close_badly} as r then\n\
                     say \"body\"\n\
                 end\n\
             catch error of Runtime problem\n\
                 set r to n\n\
                 say r\n\
             end\n\
         end\n\
         using good as r then\n\
             say \"after\"\n\
         end\n";
    let (output, _) = both_ok(source);
    assert_eq!(
        output,
        vec![
            "body", "closing", "1", "body", "closing", "2", "body", "closing", "3", "after", "good"
        ],
        "a close failure caught in a loop must leave no stale resource scope"
    );
}

#[test]
fn edge_builtin_close_is_dispatched_identically_on_both_engines() {
    let (output, _) = both_ok("using {close: time_now} as r then\n    say \"body\"\nend\n");
    assert_eq!(output, vec!["body"]);

    let error = both_fail("using {close: uppercase} as r then\n    say \"body\"\nend\n");
    assert_eq!(error.label(), "RuntimeError");
}

#[test]
fn edge_using_object_method_close_is_outside_the_field_protocol() {
    let error = both_fail(
        "object Resource\n\
             to can close()\n\
                 say \"closed\"\n\
             end\n\
         end\n\
         using Resource as r then\n\
             say \"body\"\n\
         end\n",
    );
    assert_eq!(error.label(), "RuntimeError");
    assert_eq!(
        error.message(),
        "Resource has no 'close' function",
        "an object method is not a `close` field"
    );
}
