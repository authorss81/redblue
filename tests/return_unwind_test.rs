//! `give back` and `return` leave the function from any block.
//!
//! Before this, a return was only the value of the statement it was written as,
//! so a return inside an `if` left the `if` and not the function. These tests
//! run every source through both engines, because the two disagreed about the
//! shape as well as about the answer: `pick(yes)` answered `second` on the
//! tree-walker and `5` then `nothing` on the bytecode VM.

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

/// The value a source ended with, on both engines, after checking they agree.
#[track_caller]
fn both_value(source: &str) -> Outcome {
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.agrees_with(&byte),
        "the engines disagreed\ntree-walking: {:?} / {:?}\nbytecode: {:?} / {:?}\nsource:\n{source}",
        tree.output,
        tree.value,
        byte.output,
        byte.value
    );
    tree
}

#[test]
fn give_back_leaves_an_if_from_either_branch_on_both_engines() {
    both_print(
        "to pick(flag)\n\
         \x20   if flag is yes then\n\
         \x20       give back \"first\"\n\
         \x20   end\n\
         \x20   give back \"second\"\n\
         end\n\
         say pick(yes)\n\
         say pick(no)\n",
        &["first", "second"],
    );
    both_print(
        "to max(a, b)\n\
         \x20   if a > b then\n\
         \x20       give back a\n\
         \x20   else\n\
         \x20       give back b\n\
         \x20   end\n\
         end\n\
         say max(9, 2)\n\
         say max(3, 5)\n",
        &["9", "5"],
    );
}

#[test]
fn give_back_leaves_each_loop_on_both_engines() {
    let for_each = "to find(xs, t)\n\
         \x20   for each x in xs\n\
         \x20       if x is t then\n\
         \x20           give back x\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say find([1, 2, 3], 2)\n";
    both_print(for_each, &["2"]);

    let for_range = "to find()\n\
         \x20   for each i from 1 to 5\n\
         \x20       if i is 3 then\n\
         \x20           give back i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say find()\n";
    both_print(for_range, &["3"]);

    let while_loop = "to find()\n\
         \x20   set i to 0\n\
         \x20   while i < 10\n\
         \x20       set i to i + 1\n\
         \x20       if i is 4 then\n\
         \x20           give back i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say find()\n";
    both_print(while_loop, &["4"]);

    let repeat = "to find()\n\
         \x20   set i to 0\n\
         \x20   repeat 10 times\n\
         \x20       set i to i + 1\n\
         \x20       if i is 5 then\n\
         \x20           give back i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say find()\n";
    both_print(repeat, &["5"]);
}

#[test]
fn return_leaves_each_block_on_both_engines() {
    let if_branch = "to f(flag)\n\
         \x20   if flag then\n\
         \x20       return \"if\"\n\
         \x20   end\n\
         \x20   return \"no\"\n\
         end\n\
         say f(yes)\n";
    both_print(if_branch, &["if"]);

    let unless_branch = "to f(flag)\n\
         \x20   unless flag then\n\
         \x20       return \"unless\"\n\
         \x20   end\n\
         \x20   return \"no\"\n\
         end\n\
         say f(no)\n";
    both_print(unless_branch, &["unless"]);

    let try_body = "to f()\n\
         \x20   try\n\
         \x20       return \"try\"\n\
         \x20   catch e\n\
         \x20       return \"catch\"\n\
         \x20   end\n\
         end\n\
         say f()\n";
    both_print(try_body, &["try"]);

    let catch_body = "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   catch e\n\
         \x20       return \"catch\"\n\
         \x20   end\n\
         \x20   return \"no\"\n\
         end\n\
         say f()\n";
    both_print(catch_body, &["catch"]);

    let finally_body = "to f()\n\
         \x20   try\n\
         \x20       return \"body\"\n\
         \x20   finally\n\
         \x20       say \"cleanup\"\n\
         \x20   end\n\
         end\n\
         say f()\n";
    both_print(finally_body, &["cleanup", "body"]);
}

#[test]
fn statement_after_return_does_not_run_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   give back 1\n\
         \x20   say \"unreachable\"\n\
         end\n\
         say f()\n",
        &["1"],
    );
    both_print(
        "to f()\n\
         \x20   return 1\n\
         \x20   say \"unreachable\"\n\
         end\n\
         say f()\n",
        &["1"],
    );
}

#[test]
fn edge_recursive_base_case_two_blocks_deep_on_both_engines() {
    both_print(
        "to fact(n)\n\
         \x20   if n is 0 then\n\
         \x20       give back 1\n\
         \x20   end\n\
         \x20   give back n * fact(n - 1)\n\
         end\n\
         say fact(5)\n",
        &["120"],
    );
    both_print(
        "to count_down(n)\n\
         \x20   if n is 0 then\n\
         \x20       give back 0\n\
         \x20   end\n\
         \x20   give back count_down(n - 1)\n\
         end\n\
         say count_down(3)\n",
        &["0"],
    );
    both_print(
        "to deep(n)\n\
         \x20   if n is 0 then\n\
         \x20       if yes then\n\
         \x20           give back 100\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back n + deep(n - 1)\n\
         end\n\
         say deep(3)\n",
        &["106"],
    );
}

#[test]
fn edge_return_in_both_branches_and_finally_on_both_engines() {
    both_print(
        "to both(flag)\n\
         \x20   if flag then\n\
         \x20       give back \"yes\"\n\
         \x20   else\n\
         \x20       give back \"no\"\n\
         \x20   end\n\
         end\n\
         say both(yes)\n\
         say both(no)\n",
        &["yes", "no"],
    );
    both_print(
        "to override()\n\
         \x20   try\n\
         \x20       give back \"body\"\n\
         \x20   finally\n\
         \x20       give back \"finally\"\n\
         \x20   end\n\
         end\n\
         say override()\n",
        &["finally"],
    );
    both_print(
        "to cleanup()\n\
         \x20   try\n\
         \x20       give back \"body\"\n\
         \x20   finally\n\
         \x20       set x to 1\n\
         \x20   end\n\
         end\n\
         say cleanup()\n",
        &["body"],
    );
}

#[test]
fn edge_valueless_return_from_nested_block_is_nothing_on_both_engines() {
    let outcome = both_value(
        "to f(flag)\n\
         \x20   if flag then\n\
         \x20       give back\n\
         \x20   end\n\
         \x20   give back 7\n\
         end\n\
         f(yes)\n",
    );
    assert_eq!(
        outcome.value,
        Ok(Value::Nothing()),
        "a valueless `give back` inside an `if` should answer nothing"
    );
    let outcome = both_value(
        "to f(flag)\n\
         \x20   return\n\
         end\n\
         f(yes)\n",
    );
    assert_eq!(outcome.value, Ok(Value::Nothing()));
}

#[test]
fn edge_break_and_skip_still_control_only_their_loop_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   set last to 0\n\
         \x20   for each x in [1, 2, 3, 4]\n\
         \x20       if x is 3 then\n\
         \x20           break\n\
         \x20       end\n\
         \x20       set last to x\n\
         \x20   end\n\
         \x20   give back last\n\
         end\n\
         say f()\n",
        &["2"],
    );
    both_print(
        "to f()\n\
         \x20   set seen to 0\n\
         \x20   for each x in [1, 2, 3, 4]\n\
         \x20       if x is 2 then\n\
         \x20           skip\n\
         \x20       end\n\
         \x20       set seen to seen + 1\n\
         \x20   end\n\
         \x20   give back seen\n\
         end\n\
         say f()\n",
        &["3"],
    );
}

#[test]
fn give_back_leaves_the_remaining_blocks_on_both_engines() {
    let unless_branch = "to f(flag)\n\
         \x20   unless flag then\n\
         \x20       give back \"unless\"\n\
         \x20   end\n\
         \x20   give back \"no\"\n\
         end\n\
         say f(no)\n\
         say f(yes)\n";
    both_print(unless_branch, &["unless", "no"]);

    let catch_body = "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   catch e\n\
         \x20       give back \"catch\"\n\
         \x20   end\n\
         \x20   give back \"no\"\n\
         end\n\
         say f()\n";
    both_print(catch_body, &["catch"]);

    let finally_body = "to f()\n\
         \x20   try\n\
         \x20       say \"body\"\n\
         \x20   finally\n\
         \x20       give back \"finally\"\n\
         \x20   end\n\
         \x20   give back \"no\"\n\
         end\n\
         say f()\n";
    both_print(finally_body, &["body", "finally"]);
}

#[test]
fn return_leaves_each_loop_on_both_engines() {
    let for_each = "to f()\n\
         \x20   for each x in [1, 2, 3]\n\
         \x20       if x is 2 then\n\
         \x20           return x\n\
         \x20       end\n\
         \x20   end\n\
         \x20   return 0\n\
         end\n\
         say f()\n";
    both_print(for_each, &["2"]);

    let for_range = "to f()\n\
         \x20   for each i from 1 to 5\n\
         \x20       if i is 3 then\n\
         \x20           return i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   return 0\n\
         end\n\
         say f()\n";
    both_print(for_range, &["3"]);

    let while_loop = "to f()\n\
         \x20   set i to 0\n\
         \x20   while i < 10\n\
         \x20       set i to i + 1\n\
         \x20       if i is 4 then\n\
         \x20           return i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   return 0\n\
         end\n\
         say f()\n";
    both_print(while_loop, &["4"]);

    let repeat = "to f()\n\
         \x20   set i to 0\n\
         \x20   repeat 10 times\n\
         \x20       set i to i + 1\n\
         \x20       if i is 5 then\n\
         \x20           return i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   return 0\n\
         end\n\
         say f()\n";
    both_print(repeat, &["5"]);
}

#[test]
fn edge_give_back_in_a_catch_still_runs_the_finally_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   catch e\n\
         \x20       give back \"catch\"\n\
         \x20   finally\n\
         \x20       say \"cleanup\"\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         say f()\n",
        &["cleanup", "catch"],
    );
}

#[test]
fn edge_a_failing_return_expression_is_a_clean_error_on_both_engines() {
    let source = "to f()\n\
         \x20   if yes then\n\
         \x20       give back 1 / 0\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say f()\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a failing return expression must be reported, not swallowed"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode VM must report the same failure"
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the failure: {error}"
        );
    }
}

#[test]
fn edge_a_failing_finally_discards_the_suspended_return_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       try\n\
         \x20           give back \"body\"\n\
         \x20       finally\n\
         \x20           set x to 1 / 0\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       say \"caught\"\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         say f()\n",
        &["caught", "after"],
    );
    both_print(
        "to g()\n\
         \x20   try\n\
         \x20       try\n\
         \x20           return \"body\"\n\
         \x20       finally\n\
         \x20           set x to 1 / 0\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       say \"caught-g\"\n\
         \x20   end\n\
         \x20   return \"after-g\"\n\
         end\n\
         say g()\n",
        &["caught-g", "after-g"],
    );
}

#[test]
fn edge_a_failing_finally_discards_a_suspended_loop_signal_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       for each i in [1, 2, 3]\n\
         \x20           try\n\
         \x20               break\n\
         \x20           finally\n\
         \x20               set x to 1 / 0\n\
         \x20           end\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       say \"caught\"\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         say f()\n",
        &["caught", "after"],
    );
}

/// A failing `finally` on the way out of a `break` replaces that signal. When
/// the handler that catches the failure is written inside the loop, the break
/// must stay discarded: the loop is still running, and the failure's handler
/// decides where execution goes next. The helper call moves the failure across
/// a function boundary while the `break` is unwinding.
#[test]
fn edge_a_failing_finally_on_a_break_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines(
) {
    both_print(
        "set log to \"\"\n\
         to boom()\n\
         \x20   set bad to 1 / 0\n\
         end\n\
         to work()\n\
         \x20   for each i in [1, 2, 3]\n\
         \x20       try\n\
         \x20           try\n\
         \x20               set log to log + \"b\"\n\
         \x20               break\n\
         \x20           finally\n\
         \x20               boom()\n\
         \x20           end\n\
         \x20       catch e\n\
         \x20           set log to log + \"x\"\n\
         \x20       end\n\
         \x20       set log to log + \".\"\n\
         \x20   end\n\
         \x20   give back log\n\
         end\n\
         say work()\n",
        &["bx.bx.bx."],
    );
}

/// A failing `finally` on the way out of a `skip` replaces that signal the same
/// way, and a handler inside the loop catches the failure while the loop keeps
/// turning over.
#[test]
fn edge_a_failing_finally_on_a_skip_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines(
) {
    both_print(
        "set log to \"\"\n\
         for each i in [1, 2, 3]\n\
         \x20   try\n\
         \x20       try\n\
         \x20           set log to log + \"b\"\n\
         \x20           skip\n\
         \x20       finally\n\
         \x20           set bad to 1 / 0\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       set log to log + \"x\"\n\
         \x20   end\n\
         \x20   set log to log + \".\"\n\
         end\n\
         say log\n",
        &["bx.bx.bx."],
    );
}

/// Without a handler the failure from the cleanup is still the program's error,
/// and neither the discarded `break` nor the statements after the loop run.
#[test]
fn edge_an_uncaught_failing_finally_on_a_break_is_reported_on_both_engines() {
    let source = "for each i in [1, 2, 3]\n\
         \x20   try\n\
         \x20       break\n\
         \x20   finally\n\
         \x20       set bad to 1 / 0\n\
         \x20   end\n\
         end\n\
         say \"after\"\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "the tree-walking engine must report the cleanup failure"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode engine must report the cleanup failure"
    );
    assert!(
        tree.output.is_empty() && byte.output.is_empty(),
        "neither engine may run the statement after the loop: tree {:?}, bytecode {:?}",
        tree.output,
        byte.output
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the cleanup failure: {error}"
        );
    }
}

/// A `might fail` written around a call must still recover when the call's
/// `finally` cleanup is what fails: the cleanup failure leaves the nested
/// cleanup driver as an error, returns to the enclosing driver with the guard
/// floor restored, and is then discarded by the guard as `nothing`.
#[test]
fn edge_a_might_fail_enclosing_a_try_finally_takes_the_cleanup_failure_on_both_engines() {
    both_print(
        "to boom()\n\
         \x20   set bad to 1 / 0\n\
         end\n\
         to work()\n\
         \x20   try\n\
         \x20       say \"body\"\n\
         \x20   finally\n\
         \x20       boom()\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         set got to might fail work()\n\
         say got\n\
         say \"alive\"\n",
        &["body", "nothing", "alive"],
    );
}

/// A `might fail` written inside a `finally` body sits above the cleanup's
/// guard floor, so it still catches its own failure while the enclosing
/// region's exits are held across the cleanup.
#[test]
fn edge_a_might_fail_inside_a_failing_cleanup_takes_its_own_failure_on_both_engines() {
    both_print(
        "to boom()\n\
         \x20   set bad to 1 / 0\n\
         end\n\
         to work()\n\
         \x20   try\n\
         \x20       give back \"body\"\n\
         \x20   finally\n\
         \x20       set got to might fail boom()\n\
         \x20       say got\n\
         \x20   end\n\
         end\n\
         say work()\n",
        &["nothing", "body"],
    );
}

/// A pending `give back` whose cleanup fails is abandoned so a `catch` written
/// in the same frame takes the cleanup failure; the statements after that
/// handler decide the function's answer, not the abandoned return value.
#[test]
fn edge_a_failing_finally_on_a_pending_give_back_is_caught_by_a_same_frame_handler_on_both_engines()
{
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       try\n\
         \x20           give back \"body\"\n\
         \x20       finally\n\
         \x20           set bad to 1 / 0\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       say \"caught\"\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         say f()\n",
        &["caught", "after"],
    );
    both_print(
        "to g()\n\
         \x20   try\n\
         \x20       try\n\
         \x20           return \"body\"\n\
         \x20       finally\n\
         \x20           set bad to 1 / 0\n\
         \x20       end\n\
         \x20   catch e\n\
         \x20       say \"caught-g\"\n\
         \x20   end\n\
         \x20   return \"after-g\"\n\
         end\n\
         say g()\n",
        &["caught-g", "after-g"],
    );
}

#[test]
fn edge_a_break_in_finally_discards_a_suspended_return_on_both_engines() {
    // A `break` in the cleanup replaces the return the region was unwinding:
    // it leaves the loop, not the function, so the old value must not resume
    // after the loop ends and answer for the function.
    both_print(
        "to f()\n\
         \x20   repeat 3 times\n\
         \x20       try\n\
         \x20           give back 1\n\
         \x20       finally\n\
         \x20           break\n\
         \x20       end\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["nothing"],
    );
    // The same exit lets the rest of the function run: the trailing return is
    // reached because the break left only the loop.
    both_print(
        "to g()\n\
         \x20   repeat 3 times\n\
         \x20       try\n\
         \x20           give back 1\n\
         \x20       finally\n\
         \x20           break\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 2\n\
         end\n\
         say g()\n",
        &["2"],
    );
    // A `skip` replaces the return the same way and goes to the next turn.
    both_print(
        "to h()\n\
         \x20   set seen to 0\n\
         \x20   repeat 3 times\n\
         \x20       try\n\
         \x20           give back 1\n\
         \x20       finally\n\
         \x20           skip\n\
         \x20       end\n\
         \x20       set seen to seen + 1\n\
         \x20   end\n\
         \x20   give back seen\n\
         end\n\
         say h()\n",
        &["0"],
    );
}

#[test]
fn edge_a_failing_finally_reports_the_failure_instead_of_the_return_on_both_engines() {
    let source = "to f()\n\
         \x20   try\n\
         \x20       give back \"body\"\n\
         \x20   finally\n\
         \x20       set x to 1 / 0\n\
         \x20   end\n\
         end\n\
         say f()\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a cleanup failure must be reported, not replaced by the suspended return"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode VM must report the same failure"
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the cleanup failure: {error}"
        );
    }
}

#[test]
fn recursive_function_without_a_base_case_still_reports_the_limit() {
    let source = "to forever(n)\n\
         \x20   give back forever(n + 1)\n\
         end\n\
         say forever(0)\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a function with no base case must fail rather than run forever"
    );
    assert_eq!(
        tree.value.as_ref().err(),
        byte.value.as_ref().err(),
        "both engines should name the same recursion limit failure"
    );
}

#[test]
fn edge_give_back_in_finally_overrides_an_active_failure_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   finally\n\
         \x20       give back 42\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["42"],
    );
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   finally\n\
         \x20       return 42\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["42"],
    );
}

#[test]
fn edge_give_back_in_finally_overrides_a_failure_inside_a_loop_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   for each i in [7, 8]\n\
         \x20       try\n\
         \x20           set x to 1 / 0\n\
         \x20       finally\n\
         \x20           give back i\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say f()\n",
        &["7"],
    );
}

#[test]
fn edge_a_finally_that_falls_through_reports_the_active_failure_on_both_engines() {
    let source = "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   finally\n\
         \x20       set y to 2\n\
         \x20   end\n\
         end\n\
         say f()\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a finally that does not return must not swallow the failure"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode VM must report the same active failure"
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the active failure: {error}"
        );
    }
}

#[test]
fn edge_a_return_across_nested_functions_does_not_leak_on_both_engines() {
    both_print(
        "to inner(flag)\n\
         \x20   if flag is yes then\n\
         \x20       give back \"inner-yes\"\n\
         \x20   end\n\
         \x20   give back \"inner-no\"\n\
         end\n\
         to outer(flag)\n\
         \x20   set a to inner(flag)\n\
         \x20   if a is \"inner-yes\" then\n\
         \x20       give back \"outer-yes\"\n\
         \x20   end\n\
         \x20   give back \"outer-no\"\n\
         end\n\
         say outer(yes)\n\
         say outer(no)\n",
        &["outer-yes", "outer-no"],
    );
}

#[test]
fn edge_nested_finally_bodies_run_innermost_first_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       try\n\
         \x20           give back 1\n\
         \x20       finally\n\
         \x20           say \"inner-cleanup\"\n\
         \x20       end\n\
         \x20   finally\n\
         \x20       say \"outer-cleanup\"\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["inner-cleanup", "outer-cleanup", "1"],
    );
}

#[test]
fn edge_a_valueless_give_back_in_a_catch_still_runs_the_finally_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       set x to 1 / 0\n\
         \x20   catch error\n\
         \x20       give back\n\
         \x20   finally\n\
         \x20       say \"clean\"\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["clean", "nothing"],
    );
}

#[test]
fn edge_a_failing_return_expression_in_a_nested_block_is_reported_on_both_engines() {
    let source = "to f()\n\
         \x20   for each i in [1, 2]\n\
         \x20       if i is 2 then\n\
         \x20           give back 1 / 0\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back 0\n\
         end\n\
         say f()\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a return expression that faults must be reported, not answered"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode VM must report the same failure"
    );
    assert_eq!(
        tree.value.as_ref().err(),
        byte.value.as_ref().err(),
        "both engines should name the same failure"
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the failing return expression: {error}"
        );
    }
}

#[test]
fn edge_a_return_in_finally_overrides_a_suspended_break_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   for each x in [1, 2, 3]\n\
         \x20       try\n\
         \x20           break\n\
         \x20       finally\n\
         \x20           give back \"fin\"\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back \"after\"\n\
         end\n\
         say f()\n",
        &["fin"],
    );
}

#[test]
fn edge_a_skip_in_finally_discards_a_suspended_return_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   set n to 0\n\
         \x20   while n < 3\n\
         \x20       set n to n + 1\n\
         \x20       try\n\
         \x20           give back \"ret\"\n\
         \x20       finally\n\
         \x20           skip\n\
         \x20       end\n\
         \x20   end\n\
         \x20   give back \"done\"\n\
         end\n\
         say f()\n",
        &["done"],
    );
}

#[test]
fn edge_a_return_nested_in_a_loop_inside_finally_leaves_the_function_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       give back \"try\"\n\
         \x20   finally\n\
         \x20       for each x in [1, 2, 3]\n\
         \x20           if x is 2 then\n\
         \x20               give back \"fin\"\n\
         \x20           end\n\
         \x20       end\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["fin"],
    );
}

#[test]
fn edge_a_valueless_return_in_finally_overrides_a_valued_one_on_both_engines() {
    both_print(
        "to f()\n\
         \x20   try\n\
         \x20       give back \"try\"\n\
         \x20   finally\n\
         \x20       give back nothing\n\
         \x20   end\n\
         end\n\
         say f()\n",
        &["nothing"],
    );
}

#[test]
fn edge_a_failing_return_expression_in_finally_is_reported_on_both_engines() {
    let source = "to f()\n\
         \x20   try\n\
         \x20       give back \"body\"\n\
         \x20   finally\n\
         \x20       give back 1 / 0\n\
         \x20   end\n\
         end\n\
         say f()\n";
    let tree = tree_walk(source);
    let byte = bytecode(source);
    assert!(
        tree.value.is_err(),
        "a failing return expression in `finally` must be reported, not swallowed"
    );
    assert!(
        byte.value.is_err(),
        "the bytecode VM must report the same failure"
    );
    assert_eq!(
        tree.value.as_ref().err(),
        byte.value.as_ref().err(),
        "both engines should name the same failure"
    );
    for (engine, outcome) in [("tree-walking", &tree), ("bytecode", &byte)] {
        let error = outcome
            .value
            .as_ref()
            .expect_err("the outcome was checked to be a failure");
        assert!(
            error.contains("Division by zero"),
            "{engine} should name the failing return expression: {error}"
        );
    }
}
