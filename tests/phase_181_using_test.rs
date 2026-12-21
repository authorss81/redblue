//! Phase 181 — block-scoped deterministic cleanup with
//! `using <expr> as <name> then ... end`.
//!
//! A `using` block binds its resource to a name that is only live for the body,
//! and runs the resource's zero-argument `close` function on every way out of
//! the block: normal completion, an early `give back`, a loop exit, and a
//! runtime failure. Nested blocks close in LIFO order, and a failing close
//! replaces whatever was unwinding.

use redblue::bytecode::vm::BytecodeVm;
use redblue::{compile_source, run_isolated, Error, Value};

fn tree(source: &str) -> Result<(Vec<String>, Value), Error> {
    let tokens = redblue::lexer::Lexer::tokenize(source)?;
    let program = redblue::parser::parse(tokens)?;
    redblue::analyzer::analyze(&program)?;
    let (mut vm, result) = run_isolated(&program);
    let output = vm.take_output();
    result.map(|value| (output, value))
}

fn compiled(source: &str) -> Result<(Vec<String>, Value), Error> {
    let chunk = compile_source(source)?;
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    let output = vm.take_output();
    result.map(|value| (output, value))
}

#[track_caller]
fn both_ok(source: &str) -> (Vec<String>, Value) {
    let walked = tree(source);
    let compiled = compiled(source);
    let walked = walked.unwrap_or_else(|error| panic!("tree-walker refused:\n{source}\n{error:?}"));
    let compiled =
        compiled.unwrap_or_else(|error| panic!("bytecode VM refused:\n{source}\n{error:?}"));
    assert_eq!(
        compiled, walked,
        "the two engines disagree on:\n{source}"
    );
    walked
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
}
