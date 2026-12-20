//! Natural English pattern matching: `when value matches pattern then ... end`.
//!
//! Every behaviour is checked on both engines because a form that works on one
//! frontend and is a parser error on the other is not a language feature.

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
            x.label() == y.label()
                && x.message() == y.message()
                && x.span().map(|span| span.line) == y.span().map(|span| span.line)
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
fn when_matches_literals_lists_records_and_rest_on_both_engines() {
    let lines = output(
        r#"
set value to 2
when value matches 1 then
    say "one"
matches 2 then
    say "two"
otherwise
    say "other"
end

set payload to {status: 200, data: [1, 2, 3]}
when payload matches {status: 404} then
    say "not found"
matches {status: 200, data: [first, ...rest]} then
    say first
    say rest
otherwise
    say "unexpected"
end

set t to "hello"
when t matches "hello" then
    say "greeting"
end
"#,
    );
    assert_eq!(lines, vec!["two", "1", "[2, 3]", "greeting"]);
}

#[test]
fn edge_when_guards_and_overlapping_arms_are_ordered_first_match() {
    let lines = output(
        r#"
set n to 5
when n matches x if x is greater than 10 then
    say "large"
matches x if x is greater than 3 then
    say "medium"
matches x then
    say "small"
end

set pair to [2, 2]
when pair matches [2, second] then
    say second
matches [first, ...rest] then
    say "later arm"
otherwise
    say "not duplicate"
end

set warm to yes
when warm matches 1 then
    say "impossible"
matches yes if no then
    say "never"
otherwise
    say "fallback"
end
"#,
    );
    assert_eq!(lines, vec!["medium", "2", "fallback"]);
}

#[test]
fn edge_when_non_exhaustive_without_otherwise_is_runtime_failure() {
    let source = r#"
set value to 5
when value matches 1 then
    say "one"
matches 2 then
    say "two"
end
"#;
    let outcome = both(source);
    assert!(
        outcome.output.is_empty(),
        "nothing should run when no arm matches"
    );
    let error = outcome
        .result
        .expect_err("a non-exhaustive when must fail at runtime");
    assert_eq!(error.label(), "RuntimeError");
    let message = error.message();
    assert!(
        message.contains("when") && message.contains("matched"),
        "the failure should say the when statement matched nothing, got: {message}"
    );
}

#[test]
fn edge_when_malformed_patterns_are_refused_at_parse_time() {
    for (pattern, why) in [
        ("[x, x]", "duplicate binding"),
        ("{a: x, b: x}", "nested duplicate binding"),
        ("[...rest, tail]", "rest pattern not last"),
        ("[...a, ...b]", "two rest patterns"),
        ("{a:}", "missing field pattern"),
        ("[1,", "unterminated list pattern"),
    ] {
        let source =
            format!("set value to [1, 2]\nwhen value matches {pattern} then\n    say x\nend\n");
        let tokens = redblue::lexer::Lexer::tokenize(&source)
            .unwrap_or_else(|_| panic!("{why}: source should lex"));
        let error = redblue::parser::parse(tokens).err().unwrap_or_else(|| {
            panic!("{why}: pattern `{pattern}` should be refused, parsed as Ok")
        });
        let message = error.message().to_string();
        assert!(
            message.to_lowercase().contains("pattern"),
            "{why}: refusal for `{pattern}` should name the pattern, got: {message}"
        );
    }
}

#[test]
fn edge_when_empty_and_singleton_patterns_do_not_confuse_types_or_bounds() {
    let lines = output(
        r#"
set empty to []
when empty matches [x, ...rest] then
    say "nonempty"
matches [] then
    say "empty"
otherwise
    say "not a list"
end

set one to [7]
when one matches [] then
    say "empty"
matches [only] then
    say only
otherwise
    say "wrong length"
end

set text to "abc"
when text matches [a, b] then
    say "list"
otherwise
    say "type mismatch handled"
end

set rec to {a: 1}
when rec matches {a: value, b: missing} then
    say missing
matches {a: value} then
    say value
otherwise
    say "no record match"
end
"#,
    );
    assert_eq!(lines, vec!["empty", "7", "type mismatch handled", "1"]);
}

#[test]
fn edge_when_arms_have_local_bindings_and_guards_propagate_errors() {
    let lines = output(
        r#"
set x to 99
when [1] matches [x] then
    say x
end
say x

when 1 matches x if no then
    say "never"
otherwise
    say x
end
say x
"#,
    );
    assert_eq!(lines, vec!["1", "99", "99", "99"]);

    let caught = output(
        r#"
try
    when 1 matches x if 1 / 0 is greater than 0 then
        say x
    otherwise
        say "fallback"
end
catch error
    say "caught"
end
"#,
    );
    assert_eq!(
        caught,
        vec!["caught"],
        "a guard failure must propagate rather than selecting otherwise"
    );

    let guard_mismatch = both(
        r#"
set value to 1
when value matches x if missing then
    say x
otherwise
    say "fallback"
end
"#,
    );
    assert!(guard_mismatch.result.is_err());
    assert_eq!(
        guard_mismatch.result.err().unwrap().label(),
        "AnalyzerError"
    );
}

#[test]
fn edge_when_unicode_and_deeply_nested_patterns_match() {
    let lines = output(
        r#"
set doc to {name: "日本語", tags: ["a", "é", "🙂"], nested: {ok: yes, values: [[1], [2, 3]]}}
when doc matches {name: "日本語", tags: [first, ...rest], nested: {ok: yes, values: [[one], [two, ...more]]}} then
    say first
    say rest
    say one
    say two
    say more
otherwise
    say "miss"
end
"#,
    );
    assert_eq!(lines, vec!["a", "[é, 🙂]", "1", "2", "[3]"]);
}

#[test]
fn edge_when_identifiers_remain_ordinary_identifiers() {
    let lines = output(
        r#"
set when to 5
set matches to when + 1
set otherwise to matches + 1
say when
say matches
say otherwise
"#,
    );
    assert_eq!(lines, vec!["5", "6", "7"]);
}
