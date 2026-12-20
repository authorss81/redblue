//! Edge cases for natural English pattern matching: `when ... matches ...`.
//!
//! Every behaviour is checked on both engines — the tree-walking interpreter
//! and the bytecode VM — because a form that works on one and is a parser error
//! or a different answer on the other is not a language feature. The happy
//! paths are in `tests/pattern_matching_test.rs`; this file is the boundary
//! matrix: empty shapes, wrong lengths, wrong types, missing fields, deep
//! nesting, abrupt exits out of an arm, and the failures the feature must
//! produce rather than swallow.

use redblue::bytecode::vm::BytecodeVm;
use redblue::{compile_source, run_isolated, Error, Value};

#[derive(Debug, Clone)]
struct Outcome {
    output: Vec<String>,
    result: Result<Value, Error>,
}

fn tree_walk(source: &str) -> Outcome {
    let failed = |error: Error| Outcome {
        output: Vec::new(),
        result: Err(error),
    };
    let tokens = match redblue::lexer::Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => return failed(error),
    };
    let ast = match redblue::parser::parse(tokens) {
        Ok(ast) => ast,
        Err(error) => return failed(error),
    };
    if let Err(error) = redblue::analyzer::analyze(&ast) {
        return failed(error);
    }
    let (mut vm, result) = run_isolated(&ast);
    Outcome {
        output: vm.take_output(),
        result,
    }
}

fn bytecode(source: &str) -> Outcome {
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

fn agrees(a: &Outcome, b: &Outcome) -> bool {
    if a.output != b.output {
        return false;
    }
    match (&a.result, &b.result) {
        (Ok(x), Ok(y)) => x == y,
        (Err(x), Err(y)) => {
            x.label() == y.label() && x.message() == y.message() && x.span() == y.span()
        }
        _ => false,
    }
}

#[track_caller]
fn both(source: &str) -> Outcome {
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        agrees(&tree, &byte),
        "the two engines disagree about:\n{}\n  tree-walking: {:?}\n  bytecode:     {:?}",
        source,
        tree,
        byte
    );
    tree
}

#[track_caller]
fn output(source: &str) -> Vec<String> {
    let outcome = both(source);
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    outcome.output
}

#[test]
fn when_matches_nothing_zero_negative_and_singleton_values() {
    let lines = output(
        r#"
when nothing matches x then
    say x
otherwise
    say "miss"
end

when 0 matches -0 then
    say "zero"
otherwise
    say "miss"
end

when -5 matches -5 then
    say "negative"
otherwise
    say "miss"
end

when 5 matches -5 then
    say "wrong"
otherwise
    say "sign matters"
end

set single to [7]
when single matches [only, ...rest] then
    say only
    say rest
otherwise
    say "miss"
end
"#,
    );
    assert_eq!(
        lines,
        vec!["nothing", "zero", "negative", "sign matters", "7", "[]"]
    );
}

#[test]
fn edge_when_out_of_bounds_list_patterns_miss_cleanly() {
    let lines = output(
        r#"
when [] matches [a] then
    say "one"
matches [] then
    say "empty"
otherwise
    say "miss"
end

when [1] matches [a, b] then
    say "two"
matches [a] then
    say a
otherwise
    say "miss"
end

when [1, 2] matches [a] then
    say "short pattern should not match a longer list"
otherwise
    say "length is exact"
end

when [1, 2, 3] matches [a, ...tail] then
    say a
    say tail
otherwise
    say "miss"
end

when [] matches [...all] then
    say all
otherwise
    say "miss"
end
"#,
    );
    assert_eq!(
        lines,
        vec!["empty", "1", "length is exact", "1", "[2, 3]", "[]"]
    );
}

#[test]
fn edge_when_type_mismatches_are_misses_never_errors() {
    let lines = output(
        r#"
when "text" matches 1 then
    say "number"
otherwise
    say "text is not 1"
end

when 1 matches "1" then
    say "text"
otherwise
    say "1 is not \"1\""
end

when [1, 2] matches {a: x} then
    say "record"
otherwise
    say "list is not a record"
end

when {a: 1} matches [x] then
    say "list"
otherwise
    say "record is not a list"
end

when yes matches 1 then
    say "number"
otherwise
    say "yes is not 1"
end

when 0 matches nothing then
    say "nothing"
otherwise
    say "0 is not nothing"
end

when "hello" matches {name: x} then
    say "record"
otherwise
    say "text is not a record"
end
"#,
    );
    assert_eq!(
        lines,
        vec![
            "text is not 1",
            "1 is not \"1\"",
            "list is not a record",
            "record is not a list",
            "yes is not 1",
            "0 is not nothing",
            "text is not a record",
        ]
    );
}

#[test]
fn edge_when_missing_record_fields_miss_and_extra_fields_are_ignored() {
    let lines = output(
        r#"
set payload to {status: 200, body: {ok: yes}}
when payload matches {status: 200, body: {ok: yes}, extra: missing} then
    say "missing field should miss"
matches {status: 200, body: {ok: no}} then
    say "nested mismatch should miss"
matches {status: other} then
    say other
otherwise
    say "miss"
end

when payload matches {} then
    say "a record fits an empty record pattern"
otherwise
    say "miss"
end
"#,
    );
    assert_eq!(lines, vec!["200", "a record fits an empty record pattern"]);
}

#[test]
fn edge_when_deep_nesting_and_unicode_patterns_bind_in_source_order() {
    let lines = output(
        r#"
set doc to {label: "日本語", items: [{id: 1, tags: ["a", "é"]}, {id: 2, tags: []}]}
when doc matches {label: "日本語", items: [{id: first, tags: [head, ...tail]}, {id: second, tags: []}]} then
    say first
    say head
    say tail
    say second
otherwise
    say "miss"
end
"#,
    );
    assert_eq!(lines, vec!["1", "a", "[é]", "2"]);
}

#[test]
fn edge_when_non_exhaustive_failure_is_catchable_on_both_engines() {
    let caught = output(
        r#"
try
    when 9 matches 1 then
        say "one"
    end
    say "unreachable"
catch error
    say "caught"
end
"#,
    );
    assert_eq!(caught, vec!["caught"]);

    let outcome = both(
        r#"
when 9 matches 1 then
    say "one"
end
"#,
    );
    let error = outcome
        .result
        .expect_err("a when with no arm taken and no otherwise must fail");
    assert_eq!(error.label(), "RuntimeError");
    let message = error.message();
    assert!(
        message.contains("when") && message.contains("matched"),
        "the failure should say the when matched nothing, got: {message}"
    );
}

#[test]
fn edge_when_pattern_that_binds_twice_is_a_parser_error() {
    // Every shape that can bind a name twice, including a rest binding that
    // collides with an item binding. A rest name is still a binding of the arm,
    // so `[x, ...x]` must be refused exactly as `[x, x]` is; if it were accepted
    // the arm's `x` would mean the first element on one path and the tail on
    // another, and the two engines would have to agree on a duplicate declare.
    for source in [
        "when [1, 1] matches [x, x] then\n    say x\nend\n",
        "when {a: 1, b: 2} matches {a: x, b: x} then\n    say x\nend\n",
        "when [1, 2] matches [x, ...x] then\n    say x\nend\n",
        "when [{a: 1}, [2]] matches [{a: x}, ...x] then\n    say x\nend\n",
        "when [[1], [2]] matches [[...x], ...x] then\n    say x\nend\n",
    ] {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let error = redblue::parser::parse(tokens)
            .expect_err("a pattern binding one name twice must be refused");
        assert_eq!(error.label(), "ParserError");
        let message = error.message();
        assert!(
            message.contains("pattern") && message.contains('x'),
            "the refusal should name the pattern and the repeated name, got: {message}"
        );
    }
}

#[test]
fn edge_when_without_a_matches_arm_is_a_parser_error() {
    // `when` requires at least one `matches` arm: a zero-arm statement could
    // only ever fall through to `otherwise` or raise the no-match failure, and
    // the grammar does not allow it.
    for source in [
        "when 1 then\n    say \"one\"\nend\n",
        "when 1\n    say \"one\"\nend\n",
        "when 1 otherwise\n    say \"other\"\nend\n",
    ] {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let error = redblue::parser::parse(tokens)
            .expect_err("a when statement without a matches arm must be refused");
        assert_eq!(error.label(), "ParserError");
        let message = error.message();
        assert!(
            message.contains("matches") && message.contains("when"),
            "the refusal should name the missing matches arm, got: {message}"
        );
    }
}

#[test]
fn edge_when_pattern_nesting_limit_is_refused_not_overflowed() {
    let depth = redblue::parser::MAX_PATTERN_DEPTH + 6;
    let pattern = format!("{}x{}", "[".repeat(depth), "]".repeat(depth));
    let source = format!("when [1] matches {pattern} then\n    say x\nend\n");
    let tokens = redblue::lexer::Lexer::tokenize(&source).expect("source should lex");
    let error =
        redblue::parser::parse(tokens).expect_err("a pattern past the depth limit must be refused");
    assert_eq!(error.label(), "ParserError");
    let message = error.message();
    assert!(
        message.contains("pattern")
            && message.contains(&redblue::parser::MAX_PATTERN_DEPTH.to_string()),
        "the refusal should name the pattern and its limit, got: {message}"
    );
}

#[test]
fn edge_when_arm_break_return_and_skip_exit_like_any_other_block() {
    let lines = output(
        r#"
set seen to []
for each x in [1, 2, 3, 4]
    when x matches 2 then
        say "two"
        skip
    otherwise
        say x
    end
    say "after"
end

for each x in [1, 2, 3, 4]
    when x matches 3 then
        say "stop"
        break
    otherwise
        say x
    end
end

to classify(value)
    when value matches [1, ...rest] then
        return "starts with one"
    otherwise
        return "other"
    end
end
say classify([1, 2])
say classify([2, 3])
"#,
    );
    assert_eq!(
        lines,
        vec![
            "1",
            "after",
            "two",
            "3",
            "after",
            "4",
            "after",
            "1",
            "2",
            "stop",
            "starts with one",
            "other",
        ]
    );
}

#[test]
fn edge_when_try_finally_runs_around_an_arm_body() {
    let lines = output(
        r#"
try
    when 1 matches 1 then
        say "arm"
    end
finally
    say "finally"
end
"#,
    );
    assert_eq!(lines, vec!["arm", "finally"]);
}

#[test]
fn when_formats_to_source_that_reparses_to_the_same_output() {
    let source = r#"set value to 2
when value matches 1 then
    say "one"
matches x if x is greater than 1 then
    say x
otherwise
    say "other"
end
"#;
    let formatted =
        redblue::formatter::format(source).expect("a when statement should be formattable");
    let again = redblue::formatter::format(&formatted).expect("formatted source should format");
    assert!(
        !redblue::formatter::needs_reformat(&formatted, &again),
        "formatting a when statement should be a fixed point:\n{formatted}"
    );
    assert_eq!(output(&formatted), output(source));
}

#[test]
fn when_bound_names_are_not_reported_as_unused_by_the_linter() {
    let source = r#"
when [1, 2] matches [first, ...rest] then
    say first
    say rest
otherwise
    say "miss"
end
"#;
    let (errors, warnings) = redblue::linter::lint(source);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        warnings.is_empty(),
        "pattern bindings that are read must not be unused: {warnings:?}"
    );
}
