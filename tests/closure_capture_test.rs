//! A function value must carry the bindings that were in scope where it was
//! declared.
//!
//! `Value::Function` stored a name and a parameter list, and the body lived in
//! a flat `HashMap<String, Vec<Stmt>>` keyed by that name. A nested declaration
//! therefore lost its enclosing bindings, two nested declarations of the same
//! name overwrote each other, and a call through an alias found no body at all.
//!
//! The policy this file pins down:
//!
//! * **Capture by value, at declaration time.** A declaration copies every live
//!   local scope. A variable the body reads is the value it had where the
//!   function was written; a variable it assigns is assigned for that one call
//!   only and leaves the enclosing scope alone.
//! * **Globals are not captured.** They are read at call time, so a closure
//!   that counts in a global counts for every call.
//! * **Captured scopes sit above the caller's frames.** A closure that has
//!   escaped its defining activation reads its own environment, never a
//!   same-named binding of whoever called it.
//!
//! The programs below compute a conditional result into a variable and return
//! once after the block. `give back` now leaves the function from inside the
//! block too; the explicit single return keeps each closure body's answer clear.

use redblue::Error;
use redblue::Value;

/// Lexes and parses `source`.
#[track_caller]
fn parse(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

/// Runs `source` and returns the value of its last statement.
#[track_caller]
fn eval(source: &str) -> Value {
    let (_vm, result) = redblue::run_isolated(&parse(source));
    result.unwrap_or_else(|error| panic!("source should have run, failed with {:?}", error))
}

/// Runs `source` and returns the error it produced.
#[track_caller]
fn eval_err(source: &str) -> Error {
    let (_vm, result) = redblue::run_isolated(&parse(source));
    result.expect_err("source should have failed")
}

/// Asserts `source` runs and its last statement reads as `expected`.
#[track_caller]
fn assert_yields(source: &str, expected: &str) {
    assert_eq!(eval(source).to_string(), expected, "\nprogram:\n{source}");
}

/// Runs `source` through the bytecode compiler and then the bytecode VM.
#[track_caller]
fn eval_bytecode(source: &str) -> Result<Value, Error> {
    let chunk = redblue::compile_source(source)?;
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
}

/// Asserts both engines read the program's last statement as `expected`.
///
/// The capture policy is the language's, not one engine's: a tree-walker pass
/// alone cannot see a bytecode divergence, which is how loop capture shipped
/// broken on `rb vm` while `rb run` answered correctly.
#[track_caller]
fn assert_both_yield(source: &str, expected: &str) {
    assert_eq!(eval(source).to_string(), expected, "\nprogram:\n{source}");
    let bytecode = eval_bytecode(source).unwrap_or_else(|error| {
        panic!("bytecode should have run, failed with {error:?}\n{source}")
    });
    assert_eq!(bytecode.to_string(), expected, "\nprogram:\n{source}");
}

/// [`assert_both_yield`] through the parser alone, for programs whose runtime
/// reachability is what the test pins rather than the analyzer's view.
#[track_caller]
fn assert_both_yield_parsed(source: &str, expected: &str) {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated(&ast);
    let tree = tree.unwrap_or_else(|error| panic!("tree-walker failed with {error:?}\n{source}"));
    assert_eq!(
        tree.to_string(),
        expected,
        "tree-walker\nprogram:\n{source}"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode failed with {error:?}\n{source}"));
    assert_eq!(
        bytecode.to_string(),
        expected,
        "bytecode VM\nprogram:\n{source}"
    );
}

/// Runs `source` through both engines and asserts each reports an error
/// containing `expected`.
#[track_caller]
fn assert_both_error_containing(source: &str, expected: &str) {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated(&ast);
    let tree = tree.expect_err("the tree-walker should have failed");
    assert!(
        tree.to_string().contains(expected),
        "tree-walker error {tree:?} should contain {expected:?}\n{source}"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect_err("the bytecode VM should have failed");
    assert!(
        bytecode.to_string().contains(expected),
        "bytecode error {bytecode:?} should contain {expected:?}\n{source}"
    );
}

/// A caller's own bindings must not leak into a closure's body.
///
/// This is the case that pins the order of the scope stack: `x` is live in the
/// caller's frame with a different value, and the closure must still read the
/// `x` it was written next to.
#[test]
fn nested_declaration_sees_the_enclosing_binding() {
    assert_yields(
        "
        to make_adder(x)
            set bias to 1
            to add(y)
                give back x + y + bias
            end
            give back add
        end
        set add_tens to make_adder(10)
        give back add_tens(5)
        ",
        "16",
    );
}

#[test]
fn edge_escaped_closure_reads_its_own_environment_not_the_callers() {
    assert_yields(
        "
        to make_adder(x)
            to add(y)
                give back x + y
            end
            give back add
        end
        set add_ten to make_adder(10)
        to caller()
            set x to 1000
            give back add_ten(5)
        end
        give back caller()
        ",
        "15",
    );
}

/// Two declarations of the same nested name are two different functions.
///
/// Under the old body-by-name map the second declaration overwrote the first,
/// so both closures ran the same body.
#[test]
fn same_nested_name_declared_twice_keeps_both_bodies() {
    assert_yields(
        "
        to make_a(start)
            set count to start
            to inner()
                give back count + 1
            end
            give back inner
        end
        to make_b(start)
            set count to start
            to inner()
                give back count + 100
            end
            give back inner
        end
        set a to make_a(1)
        set b to make_b(1)
        set from_a to a()
        set from_b to b()
        give back [from_a, from_b]
        ",
        "[2, 101]",
    );
}

/// A parameter shadows a captured binding of the same name.
#[test]
fn a_parameter_shadows_what_the_declaration_captured() {
    assert_yields(
        "
        to outer(v)
            to inner(v)
                give back v * 2
            end
            give back inner(21)
        end
        give back outer(5)
        ",
        "42",
    );
}

/// Capture is a copy: assigning to a captured name inside the body changes that
/// one call and nothing outside it.
///
/// `1211` rather than `1223`: if the assignment escaped to the enclosing scope
/// the second call would start from 11 and the arithmetic would come out as
/// `1223`.
#[test]
fn capture_is_by_value_so_an_assignment_does_not_escape() {
    assert_yields(
        "
        to outer(seed)
            to bump(amount)
                set seed to seed + amount
                give back seed
            end
            set first to bump(1)
            set second to bump(1)
            give back first * 1000 + second
        end
        give back outer(10)
        ",
        "11011",
    );
}

/// A global is not part of the capture, so a closure that counts in one counts
/// for every call, including through several levels of nesting.
#[test]
fn a_global_is_read_at_call_time_not_captured() {
    assert_yields(
        "
        set ticks to 0
        to make_ticker()
            to tick()
                set ticks to ticks + 1
                give back ticks
            end
            give back tick
        end
        set a_tick to make_ticker()
        set b_tick to make_ticker()
        set one to a_tick()
        set two to b_tick()
        set three to a_tick()
        give back [one, two, three]
        ",
        "[1, 2, 3]",
    );
}

/// Three levels of nesting, each level capturing the one outside it.
#[test]
fn three_levels_of_nesting_each_capture_the_level_outside() {
    assert_yields(
        "
        to level_one(a)
            to level_two(b)
                set from_two to b * 2
                to level_three(c)
                    set from_three to c + 1
                    give back a + b + from_two + from_three
                end
                give back level_three(1)
            end
            give back level_two(10)
        end
        give back level_one(100)
        ",
        "132",
    );
}

/// Mutual recursion between two nested declarations. The second can only be
/// reached because it was declared in the scope the first closes over.
#[test]
fn nested_declarations_reach_each_other() {
    assert_yields(
        "
        to outer(n)
            to even(k)
                set answer to yes
                if k is 0 then
                    set answer to yes
                else
                    set answer to odd(k - 1)
                end
                give back answer
            end
            to odd(k)
                set answer to no
                if k is 0 then
                    set answer to no
                else
                    set answer to even(k - 1)
                end
                give back answer
            end
            give back even(n)
        end
        set ten to outer(10)
        set seven to outer(7)
        set zero to outer(0)
        give back [ten, seven, zero]
        ",
        "[yes, no, yes]",
    );
}

/// A closure that calls itself reaches its own name through the scope it was
/// declared in, 500 calls deep.
#[test]
fn a_closure_recurses_through_its_own_declaration_scope() {
    assert_yields(
        "
        to countdown(n)
            to go(k)
                set label to \"tick\"
                if k is 0 then
                    set label to \"tick\"
                else
                    set label to go(k - 1)
                end
                give back label
            end
            give back go(n)
        end
        give back countdown(500)
        ",
        "tick",
    );
}

/// Top-level mutual recursion, which must keep working: neither function closes
/// over anything.
#[test]
fn top_level_mutual_recursion_is_unchanged() {
    assert_yields(
        "
        to is_even(n)
            set answer to yes
            if n is 0 then
                set answer to yes
            else
                set answer to is_odd(n - 1)
            end
            give back answer
        end
        to is_odd(n)
            set answer to no
            if n is 0 then
                set answer to no
            else
                set answer to is_even(n - 1)
            end
            give back answer
        end
        set ten_even to is_even(10)
        set seven_even to is_even(7)
        set ten_odd to is_odd(10)
        set zero to is_even(0)
        give back [ten_even, seven_even, ten_odd, zero]
        ",
        "[yes, no, no, yes]",
    );
}

/// Reading a function value and calling it through another name: the alias must
/// run the body it was bound to. Before, the call looked the body up by the
/// *called* name and found nothing, so the alias yielded `nothing`.
#[test]
fn a_function_value_called_through_an_alias_runs_its_own_body() {
    assert_yields(
        "
        to add(a, b)
            give back a + b
        end
        set alias to add
        give back alias(2, 3)
        ",
        "5",
    );
}

/// Two closures stored in one list keep separate captures, reached by index.
#[test]
fn edge_two_closures_in_one_list_keep_separate_captures() {
    assert_yields(
        "
        to pair(a, b)
            to first(x)
                give back x + a
            end
            to second(x)
                give back x + b
            end
            give back [first, second]
        end
        set both to pair(1, 100)
        set low to both[0]
        set high to both[1]
        give back [low(0), high(0)]
        ",
        "[1, 100]",
    );
}

/// A repeated record key keeps the last value, a missing field reads as
/// `nothing`, and a closure held in a record field is still a function value.
#[test]
fn edge_a_closure_in_a_record_with_duplicate_and_missing_keys() {
    assert_yields(
        "
        to wrap(prefix)
            to label(value)
                give back prefix + value
            end
            give back {tag: \"first\", tag: \"second\", fn: label, missing: nothing}
        end
        set box to wrap(\"n=\")
        set held to box.fn
        give back [box.tag, box.missing, type_of(box.fn), type_of(held)]
        ",
        "[second, nothing, function, function]",
    );
}

/// Empty text and an empty list captured by value. A function value yields
/// `nothing` — the value of its last statement — rather than the empty list, so
/// the closure is asked for the captured values one at a time.
#[test]
fn edge_empty_captured_values_survive() {
    assert_yields(
        "
        to outer()
            set text to \"\"
            set items to []
            to describe(which)
                set answer to text
                if which is 2 then
                    set answer to items
                end
                give back answer
            end
            give back describe
        end
        set d to outer()
        set the_text to d(1)
        set the_list to d(2)
        give back [type_of(the_text), length(the_text), the_list]
        ",
        "[text, 0, []]",
    );
}

/// A declaration that captures nothing is still a function.
#[test]
fn edge_a_declaration_with_no_captured_bindings_is_a_function() {
    assert_yields(
        "
        to outer()
            to inner()
                give back 7
            end
            give back type_of(inner)
        end
        give back outer()
        ",
        "function",
    );
}

/// Numeric boundaries inside a closure body: a whole number at `2^53`, and the
/// division by zero the language rejects.
#[test]
fn edge_numeric_boundaries_inside_a_closure_are_unchanged() {
    assert_yields(
        "
        to outer(n)
            to half(x)
                give back x / 2
            end
            give back half(n)
        end
        give back outer(9007199254740993)
        ",
        "4503599627370496",
    );
    let error = eval_err(
        "
        to outer(n)
            to over(x)
                give back x / 0
            end
            give back over(n)
        end
        give back outer(1)
        ",
    );
    assert!(
        matches!(&error, Error::Runtime(message, _) if message.contains("zero")),
        "division by zero inside a closure must stay a Runtime error, got {error:?}"
    );
}

/// Unicode text captured by value and read back.
#[test]
fn edge_unicode_capture_survives() {
    assert_yields(
        "
        to outer(greeting)
            to greet(name)
                give back greeting + \" \" + name
            end
            give back greet
        end
        set greet to outer(\"こんにちは\")
        give back greet(\"🌍\")
        ",
        "こんにちは 🌍",
    );
}

/// The display of a function value, and `type_of` for one, must not leak the
/// capture or the body.
#[test]
fn edge_a_function_value_displays_as_its_declaration_name() {
    assert_yields(
        "
        to outer(n)
            to inner()
                give back n
            end
            give back [inner, type_of(inner)]
        end
        give back outer(1)
        ",
        "[<function inner>, function]",
    );
}

/// Calling a name that is not in scope inside a closure is a clean runtime
/// error naming it, not `nothing` and not a panic.
#[test]
fn edge_a_closure_calling_an_undefined_name_is_a_caught_error() {
    let error = eval_err(
        "
        to outer()
            to inner()
                no_such_helper(1)
            end
            give back inner
        end
        set broken to outer()
        give back broken()
        ",
    );
    let message = match &error {
        Error::Runtime(message, _) => message.clone(),
        other => panic!("expected a Runtime error, got {other:?}"),
    };
    assert_eq!(
        message, "Unknown function 'no_such_helper'",
        "the error must name the function that is missing"
    );
}

/// The scope stack must be balanced after a caught failure inside a closure, so
/// the same program can keep running.
#[test]
fn edge_a_caught_failure_inside_a_closure_leaves_the_stack_balanced() {
    assert_yields(
        "
        to outer(n)
            to blow_up()
                give back n / 0
            end
            to fine()
                give back n * 2
            end
            give back [blow_up, fine]
        end
        set both to outer(21)
        set caught to 0
        try
            set bad to both[0]
            set ignored to bad()
        catch error
            set caught to 1
        end
        set good to both[1]
        give back caught * 1000 + good()
        ",
        "1042",
    );
}

/// An unbounded closure recursion is a clean depth error, and the caught error
/// leaves the program able to call the closure again afterwards.
#[test]
fn edge_unbounded_closure_recursion_is_a_caught_error() {
    assert_yields(
        "
        to outer()
            to spin(n)
                spin(n + 1)
            end
            give back spin
        end
        set spin to outer()
        set caught to 0
        try
            spin(0)
        catch error
            set caught to 1
        end
        set caught_again to 0
        try
            spin(0)
        catch error
            set caught_again to 1
        end
        give back caught * 10 + caught_again
        ",
        "11",
    );
}

/// A closure declared inside a loop body must not carry the previous
/// iteration's binding: each iteration captures the scope it was written in.
/// `60` rather than `90` (all three iterations reading the last `n`).
#[test]
fn edge_a_closure_declared_in_a_loop_captures_that_iteration() {
    assert_both_yield(
        "
        set total to 0
        for each n in [10, 20, 30]
            to scaled(x)
                give back x + n
            end
            set total to total + scaled(0)
        end
        give back total
        ",
        "60",
    );
}

/// The `for ... from` form binds its variable the same way, so its closure must
/// keep the turn it was written in rather than read the last value after the
/// loop ends.
#[test]
fn edge_a_for_range_closure_captures_that_iteration() {
    assert_both_yield(
        "
        set first to nothing
        set second to nothing
        for each i from 1 to 2
            if i is 1 then
                set first to to () give back i end
            else
                set second to to () give back i end
            end
        end
        set one to first()
        set two to second()
        give back [one, two]
        ",
        "[1, 2]",
    );
}

/// Two closures written in different turns are two different captures, not two
/// names for the final value.
#[test]
fn edge_two_closures_from_different_iterations_keep_their_own_values() {
    assert_both_yield(
        "
        set first to nothing
        set second to nothing
        for each i in [1, 2]
            if i is 1 then
                set first to to () give back i end
            else
                set second to to () give back i end
            end
        end
        set one to first()
        set two to second()
        give back [one, two]
        ",
        "[1, 2]",
    );
}

/// Assigning to a captured loop variable changes the call's own copy, as it
/// does for every other captured name, so a second call does not see the first
/// call's write.
#[test]
fn edge_a_closure_assigns_only_its_own_captured_loop_variable() {
    assert_both_yield(
        "
        set first to nothing
        set second to nothing
        for each i in [1, 2]
            if i is 1 then
                set first to to ()
                    set i to i + 10
                    give back i
                end
            else
                set second to to ()
                    set i to i + 10
                    give back i
                end
            end
        end
        set once to first()
        set twice to second()
        set again to first()
        give back [once, twice, again]
        ",
        "[11, 12, 11]",
    );
}

/// An empty iterable runs no turn, so it declares no closure at all.
#[test]
fn edge_an_empty_iterable_declares_no_loop_closure() {
    assert_both_yield(
        "
        set f to nothing
        for each i in []
            set f to to () give back i end
        end
        give back f
        ",
        "nothing",
    );
}

/// A `break` before the closure is declared leaves no closure behind, and the
/// turn it stopped does not leak its variable into the next one.
#[test]
fn edge_a_break_before_the_closure_is_declared_leaves_no_capture() {
    assert_both_yield(
        "
        set calls to 0
        for each i in [1, 2]
            if i is 2 then break end
            set f to to () give back i end
            set calls to calls + f()
        end
        give back calls
        ",
        "1",
    );
}

/// A module body's loop is a loop like any other: the loop variable is the
/// turn's own, so assigning it changes that turn rather than a name the module
/// reads after the loop.
#[test]
fn edge_a_module_loop_that_assigns_its_own_variable_keeps_the_turn() {
    assert_both_yield(
        "
        module Counter
            set total to 0
            for each i in [1, 2, 3]
                set i to i * 10
                set total to total + i
            end
            to get_total()
                give back total
            end
            export get_total
        end
        give back Counter.get_total()
        ",
        "60",
    );
}

/// A `skip` starts the next turn without running the rest of this one, so it
/// replaces the per-turn scope just as a completed turn does: the closure from
/// the turn that skipped keeps nothing, and the next turn's closure keeps its
/// own value.
#[test]
fn edge_a_skip_replaces_the_iteration_scope() {
    assert_both_yield(
        "
        set first to nothing
        set second to nothing
        for each i in [1, 2, 3]
            if i is 2 then skip end
            if i is 1 then
                set first to to () give back i end
            else
                set second to to () give back i end
            end
        end
        set a to first()
        set b to second()
        give back [a, b]
        ",
        "[1, 3]",
    );
}

/// The loop variable belongs to its turn, so it is not a name the program reads
/// after the loop on either engine.
#[test]
fn edge_a_loop_variable_is_not_visible_after_the_loop() {
    let source = "
        for each i in [1, 2]
        end
        give back i
    ";
    let tree_walker = eval_err(source);
    assert!(
        tree_walker.to_string().contains("Unknown variable 'i'"),
        "tree-walker: {tree_walker}"
    );
    let bytecode = eval_bytecode(source).expect_err("the bytecode VM should not know 'i'");
    assert!(
        bytecode.to_string().contains("Unknown variable 'i'"),
        "bytecode: {bytecode}"
    );
}

/// A name first assigned inside a loop body belongs to that turn, so a closure
/// declared in the turn captures that turn's binding rather than the value
/// written later outside the loop. Both engines agree on the per-turn result.
#[test]
fn edge_a_body_local_set_is_read_live_by_both_engines() {
    assert_both_yield(
        "
        set f to nothing
        for each i in [1, 2]
            set body_only to i
            if i is 1 then
                set f to to () give back body_only end
            end
        end
        set body_only to 99
        give back f()
        ",
        "1",
    );
}

/// The reproduction from the finding: a body-local `set` in a `for each` loop
/// gets its own binding for each turn, so every closure captures its own value.
#[test]
fn edge_body_local_for_each_closures_capture_each_turn() {
    assert_both_yield(
        "
        set fs to []
        for each i in [0, 1, 2]
            set x to i * 10
            set fs to push(fs, to () give back x end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[0, 10, 20]",
    );
}

/// The same per-turn capture applies to `for ... from` turns.
#[test]
fn edge_body_local_for_range_closures_capture_each_turn() {
    assert_both_yield(
        "
        set fs to []
        for each i from 1 to 3
            set x to i * 10
            set fs to push(fs, to () give back x end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[10, 20, 30]",
    );
}

/// A body-local name is gone when the loop leaves: reading it afterwards is an
/// `Unknown variable` error on both engines.
#[test]
fn edge_body_local_set_is_not_visible_after_the_loop() {
    let source = "
        for each i in [1, 2]
            set body_only to i
        end
        give back body_only
    ";
    let tree_walker = eval_err(source);
    assert!(
        tree_walker
            .to_string()
            .contains("Unknown variable 'body_only'"),
        "tree-walker: {tree_walker}"
    );
    let bytecode = eval_bytecode(source).expect_err("the bytecode VM should not know 'body_only'");
    assert!(
        bytecode
            .to_string()
            .contains("Unknown variable 'body_only'"),
        "bytecode: {bytecode}"
    );
}

/// A name already bound before the loop is still that outer binding: assigning
/// it inside the body updates it, and the final value is read after the loop.
#[test]
fn edge_body_local_set_updates_an_enclosing_binding() {
    assert_both_yield(
        "
        set total to 0
        for each i in [1, 2, 3]
            set total to total + i
        end
        give back total
        ",
        "6",
    );
}

/// An empty iterable runs no turn at all, so its body-local name is never born.
#[test]
fn edge_body_local_empty_iterable_runs_no_turn() {
    assert_both_yield(
        "
        set seen to []
        for each i in []
            set body_only to i
            set seen to push(seen, body_only)
        end
        give back seen
        ",
        "[]",
    );
}

/// One turn still gets its own body-local binding that its closure captures.
#[test]
fn edge_body_local_singleton_turn_captures_its_closure() {
    assert_both_yield(
        "
        set f to nothing
        for each i in [42]
            set x to i + 1
            set f to to () give back x end
        end
        give back f()
        ",
        "43",
    );
}

/// `skip` and `break` end their turns cleanly: each closure keeps the body-local
/// value of the turn that declared it.
#[test]
fn edge_body_local_skip_and_break_turns_capture_their_own_value() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2, 3, 4]
            set x to i * 10
            set fs to push(fs, to () give back x end)
            if i is 2 then skip end
            if i is 3 then break end
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[10, 20, 30]",
    );
}

/// A nested loop gives each inner turn its own binding while the outer turn's
/// body-local binding stays visible to the closures the inner turns declare.
#[test]
fn edge_body_local_nested_loops_capture_their_own_turns() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set x to i * 10
            for each j in [1, 2]
                set y to x + j
                set fs to push(fs, to () give back y end)
            end
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[11, 12, 21, 22]",
    );
}

/// A closure over a turn-local body name reads and assigns its own captured copy,
/// so a call never changes another call's or another turn's binding.
#[test]
fn edge_body_local_closure_reads_and_assigns_its_turn_copy() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set counter to i * 10
            set fs to push(fs, to (step)
                set counter to counter + step
                give back counter
            end)
        end
        set first to fs[0]
        set second to fs[1]
        give back [first(1), first(1), second(5), second(5)]
        ",
        "[11, 11, 25, 25]",
    );
}

/// A `while` written inside a `for each` does not open its own turn scope, so
/// its body-local `set` lands in the enclosing sequence turn and a closure
/// declared after the `while` sees that turn's last written value.
#[test]
fn edge_body_local_while_inside_for_each_closures_share_the_turn_scope() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set n to 0
            while n < 2
                set scratch to i * 10 + n
                set n to n + 1
            end
            set fs to push(fs, to () give back scratch end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[11, 21]",
    );
}

/// A `repeat ... times` written inside a `for each` does not open its own turn
/// scope: its body-local `set` shares the enclosing sequence turn, so a closure
/// declared after the `repeat` reads that turn's value on both engines.
#[test]
fn edge_body_local_repeat_times_inside_for_each_shares_turn_scope() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set n to 0
            repeat 2 times
                set scratch to i * 10 + n
                set n to n + 1
            end
            set fs to push(fs, to () give back scratch end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[11, 21]",
    );
}

/// A `repeat ... until` written inside a `for each` shares the enclosing turn
/// scope exactly as `repeat ... times` and `while` do, on both engines.
#[test]
fn edge_body_local_repeat_until_inside_for_each_shares_turn_scope() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set n to 0
            repeat
                set scratch to i * 10 + n
                set n to n + 1
            until n is 2
            set fs to push(fs, to () give back scratch end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[11, 21]",
    );
}

/// With no enclosing sequence loop, a `repeat` body-local `set` belongs to the
/// enclosing scope (a global at top level), so it stays visible after the loop.
#[test]
fn edge_body_local_top_level_repeat_keeps_body_local_in_enclosing_scope() {
    assert_both_yield(
        "
        set total to 0
        repeat 2 times
            set last to total + 1
            set total to total + 1
        end
        set after_times to last
        repeat
            set until_last to after_times * 10
            set total to total + 1
        until total is 3
        give back [after_times, until_last, total]
        ",
        "[2, 20, 3]",
    );
}

/// A `repeat` body-local name inside a `for each` belongs to that turn, not to
/// the program: reading it after the outer loop is an `Unknown variable` error
/// on both engines.
#[test]
fn edge_body_local_repeat_inside_for_each_is_gone_after_outer_loop() {
    for source in [
        "
        for each i in [1]
            repeat 1 times
                set repeat_times_only to i
            end
        end
        give back repeat_times_only
        ",
        "
        for each i in [1]
            repeat
                set repeat_until_only to i
            until yes is yes
        end
        give back repeat_until_only
        ",
    ] {
        let name = if source.contains("repeat_times_only") {
            "repeat_times_only"
        } else {
            "repeat_until_only"
        };
        assert_both_error_containing(source, &format!("Unknown variable '{name}'"));
    }
}

/// A `try`/`catch`/`finally` written inside a `for each` runs in child frames
/// but is lexically inside the turn, so names first bound by `set` in its
/// handler bodies join the enclosing turn scope on both engines.
#[test]
fn edge_body_local_try_catch_finally_inside_for_each_shares_turn_scope() {
    assert_both_yield(
        "
        set fs to []
        for each i in [1, 2]
            set caught to 0
            try
                set bad to 1 + \"one\"
            catch error
                set from_catch to i * 10
                set caught to from_catch
            finally
                set from_finally to i * 10 + 1
            end
            set after to caught + from_finally
            set fs to push(fs, to () give back [caught, from_finally, after] end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[[10, 11, 21], [20, 21, 41]]",
    );
}

/// Handler-body locals belong to the turn, not the program: reading a name
/// first set in `catch` or `finally` after the outer loop is an
/// `Unknown variable` error on both engines.
#[test]
fn edge_body_local_try_handler_name_is_gone_after_outer_loop() {
    for source in [
        "
        for each i in [1]
            try
                set bad to 1 + \"one\"
            catch error
                set catch_only to i
            end
        end
        give back catch_only
        ",
        "
        for each i in [1]
            try
                set bad to 1 + \"one\"
            catch error
                set caught to i
            finally
                set finally_only to i + 1
            end
        end
        give back finally_only
        ",
    ] {
        let name = if source.contains("catch_only") {
            "catch_only"
        } else {
            "finally_only"
        };
        assert_both_error_containing(source, &format!("Unknown variable '{name}'"));
    }
}

/// A function call is not lexically inside the caller's loop: the callee's
/// `set` must not land in the caller's turn scope, and the caller's turn scope
/// must be restored after the call so names set afterwards still capture per
/// turn. The callee's new name keeps normal function semantics (a global) and
/// is read live by the caller's closure, not captured into the turn.
#[test]
fn edge_body_local_function_call_inside_for_each_clears_and_restores_turn_scope() {
    assert_both_yield(
        "
        to make_inner()
            set inner to 7
            give back inner
        end
        set fs to []
        for each i in [1, 2]
            set turn_copy to i * 10
            set got to make_inner()
            set after to i * 100
            set fs to push(fs, to () give back [got, turn_copy, after, inner] end)
        end
        set inner to 99
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[[7, 10, 100, 99], [7, 20, 200, 99]]",
    );
}

/// A `for each` written inside a `while` still opens its own per-turn scope, so
/// each inner turn captures its own body-local binding.
#[test]
fn edge_body_local_for_each_inside_while_captures_each_turn() {
    assert_both_yield(
        "
        set fs to []
        set n to 0
        while n < 2
            for each i in [1, 2]
                set x to n * 10 + i
                set fs to push(fs, to () give back x end)
            end
            set n to n + 1
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back out
        ",
        "[1, 2, 11, 12]",
    );
}

/// A declared module's body inside a loop keeps its own module boundary: a
/// body-local `set` does not land in the enclosing loop turn scope, and the
/// module's exported function still reads its own hidden binding.
#[test]
fn edge_body_local_module_declared_inside_a_loop_keeps_its_boundary() {
    assert_both_yield_parsed(
        "
        set out to []
        for each i in [1, 2]
            module Reader
                set hidden to i * 10
                to read_hidden()
                    give back hidden
                end
                export read_hidden
            end
            set leaked to \"no\"
            try
                set probe to hidden
                set leaked to \"yes\"
            catch error
                set leaked to \"no\"
            end
            set out to push(out, [Reader.read_hidden(), leaked])
            break
        end
        give back out
        ",
        "[[10, no]]",
    );
}

/// A `for each` loop inside a declared module's body gives each turn its own
/// body-local binding; the exported function called through an `import` reads
/// each turn's captured value and the body-local name never leaks to globals.
#[test]
fn edge_body_local_loop_in_a_declared_module_stays_per_turn() {
    let source = "
        module Counter
            set fs to []
            for each i in [1, 2, 3]
                set x to i * 10
                set fs to push(fs, to () give back x end)
            end
            to values()
                set out to []
                for each f in fs
                    set out to push(out, f())
                end
                give back out
            end
            export values
        end
        import Counter
        Counter.values()
    ";
    assert_both_yield_parsed(source, "[10, 20, 30]");
    assert_both_error_containing(
        "
        module Counter
            set fs to []
            for each i in [1, 2, 3]
                set x to i * 10
                set fs to push(fs, to () give back x end)
            end
            to values()
                set out to []
                for each f in fs
                    set out to push(out, f())
                end
                give back out
            end
            export values
        end
        import Counter
        set values_seen to Counter.values()
        give back x
        ",
        "Unknown variable 'x'",
    );
}

/// A file module imported from its own directory gives each `for each` turn in
/// its exported function a fresh body-local binding. The importer calls the
/// closures the module returns, and the body-local name never leaks into the
/// importing program's globals.
#[test]
fn edge_body_local_loop_in_an_imported_module_file_captures_each_turn() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/closure-capture-test")
        .join("body-local-module-file");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/Turns.rb"),
        "module Turns\n\
         \x20   to closures()\n\
         \x20       set fs to []\n\
         \x20       for each i in [1, 2, 3]\n\
         \x20           set x to i * 10\n\
         \x20           set fs to push(fs, to () give back x end)\n\
         \x20       end\n\
         \x20       give back fs\n\
         \x20   end\n\
         \x20   export closures\n\
         end\n",
    )
    .expect("module file should be writable");

    let source = "import Turns as T\n\
                  set fs to T.closures()\n\
                  set out to []\n\
                  for each f in fs\n\
                      set out to push(out, f())\n\
                  end\n\
                  give back out\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated_in(&ast, &dir);
    let tree = tree.expect("the tree-walking VM should run the imported module");
    assert_eq!(tree.to_string(), "[10, 20, 30]", "tree-walker module file");

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect("the bytecode VM should run the imported module");
    assert_eq!(
        bytecode.to_string(),
        "[10, 20, 30]",
        "bytecode VM module file"
    );

    let leak = "import Turns as T\nset fs to T.closures()\ngive back x\n";
    let tokens = redblue::lexer::Lexer::tokenize(leak).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated_in(&ast, &dir);
    let tree = tree.expect_err("the tree-walking VM should not see the module's body-local");
    assert!(
        tree.to_string().contains("Unknown variable 'x'"),
        "tree-walker leak read: {tree}"
    );
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect_err("the bytecode VM should not see the module's body-local");
    assert!(
        bytecode.to_string().contains("Unknown variable 'x'"),
        "bytecode leak read: {bytecode}"
    );
}

/// A `while` inside a `for each` inside a declared module body writes its
/// body-local `set` into the enclosing turn scope, not a transient `while`
/// scope, so a closure declared after the `while` and a direct read in the same
/// turn both see the value on both engines.
#[test]
fn edge_body_local_while_inside_for_each_in_a_declared_module_stays_per_turn() {
    assert_both_yield_parsed(
        "
        module Together
            set fs to []
            for each i in [1, 2]
                set n to 0
                while n < 2
                    set scratch to i * 10 + n
                    set n to n + 1
                end
                set after to scratch
                set fs to push(fs, to () give back [scratch, after] end)
            end
            to values()
                set out to []
                for each f in fs
                    set out to push(out, f())
                end
                give back out
            end
            export values
        end
        import Together
        Together.values()
        ",
        "[[11, 11], [21, 21]]",
    );
}

/// The same `while` inside `for each` combination in an imported module file:
/// the exported function's turn scope keeps the body-local `set` from the
/// `while`, and the closure declared after the `while` reads it on both engines.
#[test]
fn edge_body_local_while_inside_for_each_in_an_imported_module_file_stays_per_turn() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/closure-capture-test")
        .join("body-local-module-file-while");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/Together.rb"),
        "module Together\n\
         \x20   to values()\n\
         \x20       set fs to []\n\
         \x20       for each i in [1, 2]\n\
         \x20           set n to 0\n\
         \x20           while n < 2\n\
         \x20               set scratch to i * 10 + n\n\
         \x20               set n to n + 1\n\
         \x20           end\n\
         \x20           set after to scratch\n\
         \x20           set fs to push(fs, to () give back [scratch, after] end)\n\
         \x20       end\n\
         \x20       set out to []\n\
         \x20       for each f in fs\n\
         \x20           set out to push(out, f())\n\
         \x20       end\n\
         \x20       give back out\n\
         \x20   end\n\
         \x20   export values\n\
         end\n",
    )
    .expect("module file should be writable");

    let source = "import Together as T\nT.values()\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated_in(&ast, &dir);
    let tree = tree.expect("the tree-walking VM should run the imported module");
    assert_eq!(
        tree.to_string(),
        "[[11, 11], [21, 21]]",
        "tree-walker module file"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect("the bytecode VM should run the imported module");
    assert_eq!(
        bytecode.to_string(),
        "[[11, 11], [21, 21]]",
        "bytecode VM module file"
    );
}

/// With no enclosing sequence loop, a `while` / `repeat` inside a declared
/// module body writes its body-local name into the module's own scope rather
/// than a transient per-turn scope that is discarded when the turn ends. A
/// closure declared after the loop reads every body-local value, matching the
/// bytecode VM's module-local store target, and the name never leaks into the
/// importing program's globals.
#[test]
fn edge_body_local_while_in_a_declared_module_keeps_body_local_in_module_scope() {
    assert_both_yield_parsed(
        "
        module LoopScope
            set n to 0
            while n < 2
                set last to n
                set n to n + 1
            end
            repeat 2 times
                set repeat_last to n
                set n to n + 1
            end
            repeat
                set until_last to n
                set n to n + 1
            until n > 5
            to snapshot()
                give back [last, repeat_last, until_last]
            end
            export snapshot
        end
        import LoopScope
        LoopScope.snapshot()
        ",
        "[1, 3, 5]",
    );
    assert_both_error_containing(
        "
        module LoopScope
            set n to 0
            while n < 2
                set module_only to n
                set n to n + 1
            end
        end
        import LoopScope
        give back module_only
        ",
        "Unknown variable 'module_only'",
    );
}

/// A function called from a declared module body writes its fresh `set` names
/// into its own call frame, not into the module's scope: the helper still
/// returns its value, but the name is gone when the call returns, so another
/// module function reading it fails on both engines.
#[test]
fn edge_body_local_function_called_from_declared_module_keeps_fresh_set_in_its_frame() {
    assert_both_yield_parsed(
        "
        module HelperResult
            to helper()
                set leak to 41
                give back leak + 1
            end
            set seen to helper()
            to result()
                give back seen
            end
            export result
        end
        import HelperResult
        HelperResult.result()
        ",
        "42",
    );
    assert_both_error_containing(
        "
        module HelperLeak
            to helper()
                set leak to 41
                give back 1
            end
            helper()
            to peek()
                give back leak
            end
            export peek
        end
        import HelperLeak
        HelperLeak.peek()
        ",
        "Unknown variable 'leak'",
    );
    assert_both_error_containing(
        "
        module HelperLoopLeak
            to helper()
                set n to 0
                while n < 2
                    set scratch to n
                    set n to n + 1
                end
                give back scratch
            end
            helper()
            to peek()
                give back scratch
            end
            export peek
        end
        import HelperLoopLeak
        HelperLoopLeak.peek()
        ",
        "Unknown variable 'scratch'",
    );
}

/// `repeat ... times` and `repeat ... until` directly in a declared module body
/// with no enclosing sequence loop keep their body-local names in the module
/// scope on both engines; a direct failure assertion pins that the name never
/// reaches the importing program's globals.
#[test]
fn edge_body_local_repeat_in_a_declared_module_keeps_body_local_in_module_scope() {
    assert_both_yield_parsed(
        "
        module RepeatScope
            set n to 0
            repeat 2 times
                set last to n
                set n to n + 1
            end
            repeat
                set until_last to n
                set n to n + 1
            until n > 4
            to snapshot()
                give back [last, until_last]
            end
            export snapshot
        end
        import RepeatScope
        RepeatScope.snapshot()
        ",
        "[1, 4]",
    );

    let source = "
        module RepeatScope
            set n to 0
            repeat 2 times
                set repeat_only to n
                set n to n + 1
            end
        end
        import RepeatScope
        give back repeat_only
    ";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated(&ast);
    let tree_error = tree.expect_err("a module body-local repeat name must not reach globals");
    assert!(
        tree_error
            .to_string()
            .contains("Unknown variable 'repeat_only'"),
        "tree-walker error: {tree_error}"
    );
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(&chunk);
    assert!(
        result.is_err(),
        "bytecode VM must reject the leaked repeat name: {result:?}"
    );
}

/// A `try`/`catch`/`finally` inside a declared module body runs handler child
/// frames, but a fresh `set` in either handler belongs to the module's own
/// scope rather than the transient handler scope, so it survives the handler
/// and is readable later in the module body on both engines.
#[test]
fn edge_body_local_try_catch_in_a_declared_module_keeps_handler_set_in_module_scope() {
    assert_both_yield_parsed(
        "
        module HandlerScope
            try
                set bad to 1 + \"one\"
            catch error problem
                set from_catch to 40
                set from_catch to from_catch + 1
            finally
                set from_finally to 1
            end
            to snapshot()
                give back [from_catch, from_finally]
            end
            export snapshot
        end
        import HandlerScope
        HandlerScope.snapshot()
        ",
        "[41, 1]",
    );
    assert_both_error_containing(
        "
        module HandlerLeak
            try
                set bad to 1 + \"one\"
            catch error
                set handler_only to 1
            end
        end
        import HandlerLeak
        give back handler_only
        ",
        "Unknown variable 'handler_only'",
    );
}

/// The same handler-body rule when the declared module sits inside a `for each`
/// turn: the module's own scope is the durable target above the outer turn
/// scope, so the catch binding survives the handler and stays inside the module
/// on both engines.
#[test]
fn edge_body_local_try_catch_in_a_module_declared_inside_for_each_keeps_handler_set_in_module_scope(
) {
    assert_both_yield_parsed(
        "
        set observed to nothing
        for each i in [1, 2]
            module LoopHandlerScope
                try
                    set bad to 1 + \"one\"
                catch error
                    set handled to i * 10
                end
                set after to handled + 1
                to snapshot()
                    give back [handled, after]
                end
                export snapshot
            end
            set observed to LoopHandlerScope.snapshot()
            break
        end
        give back observed
        ",
        "[10, 11]",
    );
}

/// The imported module file variant: a `while` / `repeat` directly in an
/// exported function of a module file has no enclosing sequence loop, so each
/// body-local `set` survives the loop in its enclosing scope on both engines.
#[test]
fn edge_body_local_while_in_an_imported_module_file_keeps_body_local_in_enclosing_scope() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/closure-capture-test")
        .join("body-local-module-file-while-no-outer");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/LoopScopeFile.rb"),
        "module LoopScopeFile\n\
         \x20   to snapshot()\n\
         \x20       set n to 0\n\
         \x20       while n < 2\n\
         \x20           set last to n\n\
         \x20           set n to n + 1\n\
         \x20       end\n\
         \x20       repeat 2 times\n\
         \x20           set repeat_last to n\n\
         \x20           set n to n + 1\n\
         \x20       end\n\
         \x20       repeat\n\
         \x20           set until_last to n\n\
         \x20           set n to n + 1\n\
         \x20       until n > 5\n\
         \x20       give back [last, repeat_last, until_last]\n\
         \x20   end\n\
         \x20   export snapshot\n\
         end\n",
    )
    .expect("module file should be writable");

    let source = "import LoopScopeFile as L\nL.snapshot()\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (_vm, tree) = redblue::run_isolated_in(&ast, &dir);
    let tree = tree.expect("the tree-walking VM should run the imported module");
    assert_eq!(
        tree.to_string(),
        "[1, 3, 5]",
        "tree-walker module file while/repeat"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect("the bytecode VM should run the imported module");
    assert_eq!(
        bytecode.to_string(),
        "[1, 3, 5]",
        "bytecode VM module file while/repeat"
    );
}

/// A `set` of a constant inside a `for each` body still refuses to rebind it:
/// the per-turn branch must not shadow the constant with a fresh binding.
#[test]
fn edge_body_local_set_of_a_constant_inside_for_each_still_refuses() {
    assert_both_error_containing(
        "
        constant LIMIT to 1
        for each i in [1, 2]
            set LIMIT to i
        end
        ",
        "Cannot assign to constant 'LIMIT'",
    );
}

/// A fresh `set` inside a declared module body shadows a constant in the
/// module's own scope rather than rebinding the program global, and both
/// engines agree on that rule whether the constant was declared by the program
/// or by the module body itself.
#[test]
fn edge_body_local_set_in_a_declared_module_shadows_a_constant_consistently() {
    assert_both_yield_parsed(
        "
        constant OUTER to 1
        module Shadow
            set OUTER to 2
            constant LOCAL to 3
            set LOCAL to 4
            to snapshot
                return [OUTER, LOCAL]
            end
            export snapshot
        end
        [Shadow.snapshot(), OUTER, LOCAL]
        ",
        "[[2, 4], 1, 3]",
    );
}

/// A method declaration written outside an object body binds through the same
/// durable scope resolution as a plain `set`. Inside a declared module's
/// `catch`/`finally` or a `while` turn, its name must survive the transient
/// scope that is truncated when the block ends, on both engines.
#[test]
fn edge_method_declaration_inside_a_module_handler_keeps_its_durable_binding() {
    assert_both_yield_parsed(
        "
        module MethodInHandler
            try
                set bad to 1 + \"one\"
            catch error
                lru_cache to can kept()
                    give back 7
                end
            finally
                lru_cache to can final_kept()
                    give back 8
                end
            end
            set n to 0
            while n < 1
                lru_cache to can loop_kept()
                    give back 9
                end
                set n to n + 1
            end
            to snapshot()
                give back [kept(), final_kept(), loop_kept()]
            end
            export snapshot
        end
        import MethodInHandler
        MethodInHandler.snapshot()
        ",
        "[7, 8, 9]",
    );
}

/// The same nested name declared in two sibling scopes stays separate.
#[test]
fn edge_the_same_nested_name_in_two_sibling_scopes_stays_separate() {
    assert_yields(
        "
        to outer(a, b)
            to first(x)
                give back x + a
            end
            set low to first(0)
            to second(x)
                give back x + b
            end
            set high to second(0)
            give back [low, high]
        end
        give back outer(1, 2)
        ",
        "[1, 2]",
    );
}

/// Assigning to a variable of an enclosing scope reaches that scope.
///
/// A read and a write of one name now resolve the same way, which is what makes
/// capture-by-value coherent: a body that assigns to a captured name updates
/// its own copy. The same resolution also applies outside a closure — assigning
/// to a parameter from inside a loop body updates the parameter rather than
/// silently creating a global of that name. Before, `add_to(10)` answered `10`
/// and left a global `base` behind, because the loop body's scope was the only
/// one a write could reach.
#[test]
fn edge_assigning_to_an_enclosing_binding_reaches_that_binding() {
    assert_yields(
        "
        to add_to(base)
            for each v in [1, 2]
                set base to base + v
            end
            give back base
        end
        give back add_to(10)
        ",
        "13",
    );
    assert_yields(
        "
        to make()
            set hidden to 5
            give back 1
        end
        give back make()
        set seen to hidden
        give back seen
        ",
        "5",
    );
}

/// A body that assigns to a captured name updates its own copy and leaves the
/// enclosing scope's binding alone, so two closures over one name do not see
/// each other's assignments.
#[test]
fn edge_two_closures_over_one_name_do_not_share_an_assignment() {
    assert_yields(
        "
        to outer(seed)
            to left(amount)
                set seed to seed + amount
                give back seed
            end
            to right(amount)
                set seed to seed + amount
                give back seed
            end
            set one to left(10)
            set two to right(1000)
            give back [one, two]
        end
        set values to outer(5)
        set one to values[0]
        set two to values[1]
        give back [one, two]
        ",
        "[15, 1005]",
    );
}

/// A `FunctionValue` built by a Rust caller carries its declared body, so the
/// public `Value` variant is usable without the parser.
#[test]
fn a_hand_built_function_value_is_usable_and_displayed() {
    use redblue::FunctionValue;

    let tokens = redblue::lexer::Lexer::tokenize("say 1").expect("tokens");
    let program = redblue::parser::parse(tokens).expect("program");
    let body = program.statements;

    let function = Value::Function(Box::new(FunctionValue::new(
        "hand_made".to_string(),
        Vec::new(),
        redblue::FunctionBody::Statements(std::sync::Arc::new(body)),
        std::sync::Arc::new(Vec::new()),
    )));

    assert_eq!(function.to_string(), "<function hand_made>");
    assert!(function.is_truthy());
    assert_ne!(function, Value::Nothing());
}
