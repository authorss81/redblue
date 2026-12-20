//! Unwinding integrity across nested `try`/`catch`/`finally` and deep nesting.
//!
//! A `finally` is owed however its `try` region is left. A failure raised inside
//! the `catch` body used to skip the sibling `finally` on both engines, so a
//! cleanup that should have run before the outer handler did not run at all.

use redblue::bytecode::vm::BytecodeVm;
use redblue::{compile_source, run_isolated, Error, Value};

/// One engine's answer: the lines it printed and the value or failure it ended
/// with, rendered so the two engines can be compared without a float equality.
struct Outcome {
    output: Vec<String>,
    value: Result<Value, String>,
}

impl Outcome {
    fn agrees_with(&self, other: &Outcome) -> bool {
        self.output == other.output
            && match (&self.value, &other.value) {
                (Ok(a), Ok(b)) => format!("{a:?}") == format!("{b:?}"),
                (Err(a), Err(b)) => a == b,
                _ => false,
            }
    }
}

/// Runs `source` on the tree-walking VM, which is the specification.
fn tree_walk(source: &str) -> Outcome {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze(&ast).expect("source should analyze");
    let (mut vm, result) = run_isolated(&ast);
    let output = vm.take_output();
    Outcome {
        output,
        value: result.map_err(|error: Error| error.message().to_string()),
    }
}

/// Runs `source` through the bytecode compiler and the bytecode VM.
fn bytecode(source: &str) -> Outcome {
    let chunk = compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    Outcome {
        output,
        value: result.map_err(|error| error.message().to_string()),
    }
}

/// Runs `source` on both engines and asserts they printed `lines` and agreed.
#[track_caller]
fn both_print(source: &str, lines: &[&str]) {
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert_eq!(
        tree.output, lines,
        "the tree-walking VM printed {:?}, expected {:?}\nsource:\n{source}",
        tree.output, lines
    );
    assert!(
        tree.agrees_with(&byte),
        "the engines disagreed\ntree-walking: {:?} / {:?}\nbytecode: {:?} / {:?}\nsource:\n{source}",
        tree.output,
        tree.value,
        byte.output,
        byte.value
    );
}

/// Runs `source` on both engines, checks they agree, asserts both failed with a
/// message containing `needle`, and asserts both printed `lines`.
#[track_caller]
fn both_fail(source: &str, lines: &[&str], needle: &str) -> Outcome {
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert_eq!(
        tree.output, lines,
        "the tree-walking VM printed {:?}, expected {:?}\nsource:\n{source}",
        tree.output, lines
    );
    assert!(
        tree.agrees_with(&byte),
        "the engines disagreed\ntree-walking: {:?} / {:?}\nbytecode: {:?} / {:?}\nsource:\n{source}",
        tree.output,
        tree.value,
        byte.output,
        byte.value
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the source should have failed");
        assert!(
            error.contains(needle),
            "{engine} should report {needle:?}, got {error:?}"
        );
    }
    tree
}

#[test]
fn edge_a_failing_catch_still_runs_the_finally_on_both_engines() {
    let source = "set log to \"\"\n\
         try\n\
         \x20   try\n\
         \x20       set bad to 1 + \"one\"\n\
         \x20   catch error\n\
         \x20       set log to log + \"c\"\n\
         \x20       set bad to 1 / 0\n\
         \x20   finally\n\
         \x20       set log to log + \"f\"\n\
         \x20   end\n\
         catch error\n\
         \x20   set log to log + \"o\"\n\
         end\n\
         say log\n";
    both_print(source, &["cfo"]);
}

#[test]
fn edge_a_failing_catch_without_outer_handler_runs_finally_before_the_error() {
    let source = "try\n\
         \x20   set bad to 1 + \"one\"\n\
         catch error\n\
         \x20   say \"caught\"\n\
         \x20   set bad to 1 / 0\n\
         finally\n\
         \x20   say \"cleanup\"\n\
         end\n\
         say \"unreachable\"\n";
    both_fail(source, &["caught", "cleanup"], "Division by zero");
}

#[test]
fn edge_a_failing_finally_after_a_failing_catch_replaces_it() {
    let source = "try\n\
         \x20   try\n\
         \x20       set bad to 1 + \"one\"\n\
         \x20   catch error\n\
         \x20       set bad to 1 / 0\n\
         \x20   finally\n\
         \x20       set bad to 1 + \"two\"\n\
         \x20   end\n\
         catch error of Runtime problem\n\
         \x20   say problem.message\n\
         end\n";
    both_print(source, &["Cannot add non-numbers"]);
}

#[test]
fn edge_a_return_in_finally_after_a_failing_catch_overrides_the_failure() {
    let source = "to f()\n\
         \x20   try\n\
         \x20       set bad to 1 + \"one\"\n\
         \x20   catch error\n\
         \x20       set bad to 1 / 0\n\
         \x20   finally\n\
         \x20       give back \"clean\"\n\
         \x20   end\n\
         end\n\
         say f()\n";
    both_print(source, &["clean"]);
}

#[test]
fn edge_a_break_in_finally_after_a_failing_catch_drops_the_failure() {
    let source = "set log to \"\"\n\
         repeat 3 times\n\
         \x20   try\n\
         \x20       set bad to 1 + \"one\"\n\
         \x20   catch error\n\
         \x20       set log to log + \"c\"\n\
         \x20       set bad to 1 / 0\n\
         \x20   finally\n\
         \x20       set log to log + \"f\"\n\
         \x20       break\n\
         \x20   end\n\
         end\n\
         say log\n";
    both_print(source, &["cf"]);
}

#[test]
fn edge_deeply_nested_try_finally_unwinds_a_failing_catch_in_order() {
    let depth = 30usize;
    let mut source = String::from("set log to \"\"\ntry\n");
    for _ in 0..depth {
        source.push_str("try\n");
    }
    source.push_str("set bad to 1 + \"one\"\n");
    source.push_str("catch error\n    set bad to 1 / 0\n");
    source.push_str("finally\n    set log to log + \"i\"\nend\n");
    for _ in 1..depth {
        source.push_str("finally\n    set log to log + \"f\"\nend\n");
    }
    source.push_str("catch error\n    set log to log + \"o\"\nend\nsay log\n");

    let expected = format!("i{}o", "f".repeat(depth - 1));
    both_print(&source, &[expected.as_str()]);
}

#[test]
fn edge_try_nesting_past_the_parser_limit_is_a_clean_error() {
    let depth = redblue::parser::MAX_BLOCK_DEPTH + 1;
    let mut source = String::new();
    for _ in 0..depth {
        source.push_str("try\n");
    }
    source.push_str("say 1\n");
    for _ in 0..depth {
        source.push_str("finally\nend\n");
    }
    let tokens = redblue::lexer::Lexer::tokenize(&source).expect("source should lex");
    let error = redblue::parser::parse(tokens).expect_err("nesting past the limit must fail");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "expected a clean Parser error, got {error:?}"
    );
    assert!(
        error.message().contains("Blocks nest more than"),
        "expected the block-depth message, got {:?}",
        error.message()
    );
}
