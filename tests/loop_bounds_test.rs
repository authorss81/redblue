//! Every loop must be bounded, and the whole interpreter must be interruptible.
//!
//! Without a counter, a `while` whose condition never becomes false, or a
//! `repeat` with a huge count, runs until the operating system kills the
//! process. There is no limit to raise, no hook to observe and no way for a
//! test harness to bound a program: the only way to stop one is `kill -9`,
//! which `try ... catch error` cannot see and which no test can assert on.
//!
//! Two limits close that gap:
//!
//! - [`redblue::MAX_ITERATIONS`] caps the iterations of any single loop, so a
//!   runaway loop is a `RuntimeError` naming the limit that was set.
//! - a *step budget* caps the statements the VM executes in total, so a test
//!   harness can bound a whole program even when no one loop is the culprit.

use std::path::PathBuf;
use std::process::Command;

use redblue::Error;
use redblue::{Vm, MAX_ITERATIONS, MAX_ITERATIONS_ENV, MAX_STEPS};

/// A scratch directory inside `target/`, so cross-process tests never write
/// outside the project checkout.
fn scratch_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/loop-bounds");
    std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// Lexes and parses `source`.
#[track_caller]
fn parse(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

/// Runs `source` in a VM capped at `max_iterations` iterations per loop.
#[track_caller]
fn run_capped(source: &str, max_iterations: usize) -> Result<redblue::Value, Error> {
    let mut vm = Vm::with_max_iterations(max_iterations);
    vm.run(&parse(source))
}

/// The message of a resource limit, ignoring the span it carries.
///
/// Only `Error::Limit` is accepted, and the error is asked `is_resource_limit()`
/// on the way past. Both halves are load-bearing: every failure this file
/// expects comes from one of the host's own guards, so an ordinary
/// `Error::Runtime` here means a guard started reporting itself as a program's
/// own failure — and a predicate that answered `false` for a limit would hand
/// `might fail` and the guard written around a call a wrong answer.
#[track_caller]
fn limit_message(error: &Error) -> String {
    match error {
        Error::Limit(_, message, _) => {
            assert!(
                error.is_resource_limit(),
                "Error::Limit must answer `is_resource_limit()`, got {:?}",
                error
            );
            message.clone()
        }
        other => panic!(
            "a host guard must stop the program as Error::Limit, not {:?}",
            other
        ),
    }
}

/// Writes `source` to its own file inside a scratch directory and runs it in a
/// child process. The file name is unique per call so tests running in parallel
/// cannot read each other's program.
fn run_in_child(name: &str, source: &str, env: Option<(&str, &str)>) -> (i32, String, String) {
    let path = scratch_dir().join(format!("{}.rb", name));
    std::fs::write(&path, source).expect("program should be writable");

    let mut command = Command::new(env!("CARGO_BIN_EXE_rb"));
    command.arg("run").arg(&path);
    if let Some((key, value)) = env {
        command.env(key, value);
    }
    let out = command.output().expect("child process should run");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

// ---------------------------------------------------------------------------
// The reproduction: loops that never finish
// ---------------------------------------------------------------------------

/// A `while` whose condition never changes must stop with a `RuntimeError`
/// rather than run until something kills the process. This is the finding: with
/// no cap, this program never returned and no test could assert anything about
/// it.
#[test]
fn infinite_while_loop_terminates_with_a_clean_error() {
    let source =
        "set count to 0\nset stopped to 0\nwhile stopped is 0\n    set count to count + 1\nend";

    let error = run_capped(source, 50).expect_err("a loop past its cap must fail, not hang");

    assert!(
        matches!(error, Error::Limit(..)),
        "a runaway loop must be a clean error, got {:?}",
        error
    );
    let message = limit_message(&error);
    assert!(
        message.contains("50"),
        "the error must name the limit that was set, got {:?}",
        message
    );
}

/// A huge `repeat` count is the same defect: before the cap it ran for as long
/// as the host allowed.
#[test]
fn huge_repeat_count_fails_instead_of_running_forever() {
    let source = "set count to 0\nrepeat 500000000 times\n    set count to count + 1\nend";

    let error = run_capped(source, 100).expect_err("a repeat past the cap must fail");

    let message = limit_message(&error);
    assert!(
        message.contains("100"),
        "the error must name the cap, got {:?}",
        message
    );
}

/// The same runaway loop as a real process must exit 1 with the limit in its
/// message, rather than hang until an operator kills it.
#[test]
fn runaway_loop_process_exits_instead_of_hanging() {
    let (code, stdout, stderr) = run_in_child(
        "runaway_while",
        "set count to 0\nset stopped to 0\nwhile stopped is 0\n    set count to count + 1\nend\nsay \"finished\"\n",
        Some((MAX_ITERATIONS_ENV, "500")),
    );

    assert_eq!(code, 1, "a runaway loop must exit 1, stderr was {}", stderr);
    assert!(
        stderr.contains("500"),
        "the process error must name the limit, got {:?}",
        stderr
    );
    assert!(
        !stdout.contains("finished"),
        "execution must stop at the cap, not reach the statement after the loop"
    );
}

/// A runaway loop is a `RuntimeError`, so `try ... catch error` can observe it
/// from inside the language rather than only from a harness.
#[test]
fn runaway_loop_is_catchable_from_inside_redblue() {
    let source = concat!(
        "set caught to no\n",
        "set count to 0\n",
        "try\n",
        "    set stopped to 0\n",
        "    while stopped is 0\n",
        "        set count to count + 1\n",
        "    end\n",
        "catch error\n",
        "    set caught to yes\n",
        "end\n",
        "expect caught to be yes\n",
        "caught\n",
    );

    let mut vm = Vm::with_max_iterations(100);
    let value = vm
        .run(&parse(source))
        .expect("the loop's RuntimeError must be catchable");
    // The `expect caught to be yes` at the top level is the program's own check,
    // and a failed `expect` **fails the run**: `Expr::Expect` answers
    // `Err(Error::Runtime(..))` (`src/interpreter.rs:2331`) and nothing here
    // catches it, so the run coming back `Ok` already proves the `catch` fired.
    // The value below is the second, independent reading of the same run — what
    // the program *answered*, not whether it ran.
    assert_eq!(
        value,
        redblue::Value::YesNo(true),
        "the program's `caught` flag must be `yes`: the loop's RuntimeError was \
         not catchable from inside the program"
    );
}

// ---------------------------------------------------------------------------
// edge: 0 iterations, exactly max, and max + 1
// ---------------------------------------------------------------------------

/// Edge: a loop that must not iterate at all is not an error, however small the
/// cap. A cap of 1 still permits zero iterations.
///
/// The program ends on the variable the loop body would have changed, so the
/// value the run hands back is the count of turns the loop took — zero, not
/// merely "no error". A loop that ran one turn anyway would leave the variable
/// changed, and the run would answer `1` where the answer must be `0`.
#[test]
fn edge_zero_iterations_is_allowed() {
    for (name, source) in [
        (
            "repeat",
            "set n to 0\nrepeat 0 times\n    set n to 1\nend\nn",
        ),
        (
            "for each",
            "set n to 0\nfor each x in []\n    set n to 1\nend\nn",
        ),
        (
            "while",
            "set i to 0\nwhile i is 5\n    set i to i + 1\nend\ni",
        ),
    ] {
        let value = run_capped(source, 1).unwrap_or_else(|error| {
            panic!(
                "a zero-iteration {} loop must not spend budget: {:?}",
                name, error
            )
        });
        assert_eq!(
            value,
            redblue::Value::Number(0.0),
            "a zero-iteration {} loop must not run its body at all",
            name
        );
    }
}

/// Edge: a loop that runs *exactly* the cap succeeds. An off-by-one that rejects
/// `max` is the common way an iteration cap is written wrong.
///
/// The count the loop reached is the answer, not the absence of an error: a cap
/// that stopped the loop one turn early would still succeed, and the variable
/// would be one short of the cap.
#[test]
fn edge_exactly_max_iterations_succeeds() {
    for (name, source) in [
        (
            "repeat",
            "set n to 0\nrepeat 10 times\n    set n to n + 1\nend\nn",
        ),
        (
            "for each",
            "set n to 0\nfor each x in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]\n    set n to x\nend\nn",
        ),
        (
            "while",
            "set i to 0\nwhile i is not 10\n    set i to i + 1\nend\ni",
        ),
    ] {
        let value = run_capped(source, 10).unwrap_or_else(|error| {
            panic!("exactly the cap must be allowed for {}: {:?}", name, error)
        });
        assert_eq!(
            value,
            redblue::Value::Number(10.0),
            "a {} loop must run exactly the cap's ten turns, not fewer",
            name
        );
    }
}

/// Edge: one iteration past the cap is a clean error, for every loop form the
/// parser can build.
#[test]
fn edge_max_plus_one_iterations_fails() {
    for (name, source) in [
        (
            "repeat",
            "set n to 0\nrepeat 11 times\n    set n to n + 1\nend",
        ),
        (
            "for each",
            "set n to 0\nfor each x in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]\n    set n to x\nend",
        ),
        (
            "while",
            "set i to 0\nwhile i is not 11\n    set i to i + 1\nend",
        ),
    ] {
        let error = run_capped(source, 10).expect_err("one iteration past the cap must fail");
        let message = limit_message(&error);
        assert!(
            message.contains("10"),
            "the {} loop's error must name the limit, got {:?}",
            name,
            message
        );
    }
}

/// Edge: the cap is the same for every loop form. A long `for each` list is the
/// cheapest unbounded loop to write, so it must not be exempt from the bound.
#[test]
fn edge_iteration_cap_applies_to_each_loop_form() {
    let source = "set n to 0\nfor each x in [1, 2, 3, 4, 5]\n    set n to x\nend";

    let error = run_capped(source, 3).expect_err("a fourth iteration is over the cap");

    assert!(matches!(error, Error::Limit(..)), "got {:?}", error);
}

/// Edge: the per-loop cap is per *loop*, not per program. Nested loops each get
/// the full allowance, or a nested program would be bounded by the inner loop's
/// arithmetic rather than by the operator's limit.
#[test]
fn edge_nested_loops_each_get_the_full_cap() {
    let mut vm = Vm::with_max_iterations(10);
    let program = parse("set n to 0\nfor each outer in [1, 2, 3]\n    for each inner in [1, 2, 3, 4]\n        set n to n + 1\n    end\nend\nsay n");

    vm.run(&program)
        .expect("each loop stays inside the cap, so nesting must not double-charge");
    // Twelve increments: 3 outer turns of 4 inner turns each. A cap charged once
    // per program rather than once per loop would stop this part-way and fail
    // below, which a "did not fail" assertion could not see.
    assert_eq!(
        vm.take_output(),
        vec!["12".to_string()],
        "3 outer turns of 4 inner turns must add up to 12"
    );
}

// ---------------------------------------------------------------------------
// The step budget: a harness can bound a whole program
// ---------------------------------------------------------------------------

/// The per-loop cap is not enough on its own — an unbounded program can be
/// written as a million two-iteration loops — so a harness needs a budget over
/// the statements the VM runs in total.
#[test]
fn step_budget_bounds_a_program_of_many_short_loops() {
    let mut vm = Vm::with_max_steps(40);
    let program = parse(
        "set n to 0\nrepeat 100 times\n    repeat 2 times\n        set n to n + 1\n    end\nend",
    );

    let error = vm
        .run(&program)
        .expect_err("the step budget must stop a program of many short loops");

    let message = limit_message(&error);
    assert!(
        message.contains("40"),
        "the error must name the step budget, got {:?}",
        message
    );
}

/// The budget is a budget, not a failure: a program that stays inside it runs to
/// completion untouched.
#[test]
fn step_budget_does_not_fire_under_the_limit() {
    let mut vm = Vm::with_max_steps(10_000);

    vm.run(&parse(
        "set n to 0\nrepeat 10 times\n    set n to n + 1\nend\nsay n",
    ))
    .expect("a program inside the budget must run");
    // Ten turns, one line, `10`. A budget that fired one turn early would fail
    // this run, and "the run succeeded" would not have noticed.
    assert_eq!(
        vm.take_output(),
        vec!["10".to_string()],
        "a program inside the budget must run all ten turns untouched"
    );
}

/// The budget counts steps actually taken, so a loop that is never entered
/// costs its own statement and nothing more. An enormous count therefore cannot
/// spend budget it never uses.
#[test]
fn edge_step_budget_is_not_spent_by_unentered_loops() {
    for (name, source, expected) in [
        // `never` is the only line this program could print, and it must not be
        // printed: the loop's condition is false on entry, so the body runs zero
        // times.
        (
            "while",
            "set i to 5\nwhile i is 0\n    say \"never\"\nend",
            Vec::<String>::new(),
        ),
        // An empty list, a loop over it, and a line after it that *does* run —
        // which is what proves the budget was not merely enough for the first
        // statement and then spent. The body says `never` as well, so the check
        // below is the same one the `while` row gets: a body that ran at all
        // would have printed it.
        (
            "for each",
            "for each x in []\n    say \"never\"\nend\nsay \"after\"",
            vec!["after".to_string()],
        ),
    ] {
        let mut vm = Vm::with_max_steps(4);
        vm.run(&parse(source)).unwrap_or_else(|error| {
            panic!(
                "an unentered {} loop must spend no steps: {:?}",
                name, error
            )
        });
        let printed = vm.take_output();
        assert!(
            !printed.iter().any(|line| line == "never"),
            "an unentered {} loop must not run its body, and `never` is what \
             would say so. It printed {printed:?}",
            name,
        );
        assert_eq!(
            printed, expected,
            "an unentered {} loop must print exactly the lines written outside it",
            name,
        );
    }
}

/// The step budget is what makes a runaway loop *testable*, not merely
/// survivable: a harness can bound a program to a few hundred steps and assert
/// the exact error, without depending on how fast the host happens to be.
///
/// `count` is declared before the loop on purpose. Without it the body's very
/// first turn fails on an unknown variable, the budget is never reached, and the
/// assertion below is satisfied by a failure that has nothing to do with
/// stepping — a budget that stopped firing entirely would leave this test green.
#[test]
fn step_budget_makes_a_runaway_loop_assertable() {
    let mut vm = Vm::with_max_steps(200);
    let program = parse(
        "set count to 0\nset stopped to 0\nwhile stopped is 0\n    set count to count + 1\nend",
    );

    let error = vm
        .run(&program)
        .expect_err("200 steps of an endless loop must be a clean failure");

    let message = limit_message(&error);
    assert!(
        message.contains("200"),
        "the failure must be the step budget, not some other stop, got {:?}",
        message
    );
}

/// The budget is the *only* thing that stops this program: the per-loop cap is
/// left at its million-turn default, so the loop is nowhere near it, and the
/// failure names the budget of 200 rather than a loop's limit.
#[test]
fn edge_the_step_budget_stops_a_loop_the_iteration_cap_could_not() {
    let mut vm = Vm::with_max_steps(200);
    let program = parse(
        "set count to 0\nset stopped to 0\nwhile stopped is 0\n    set count to count + 1\nend",
    );

    let error = vm
        .run(&program)
        .expect_err("the budget, not the iteration cap, is what stops this");

    let message = limit_message(&error);
    assert!(
        message.starts_with("Step budget of 200"),
        "the budget must be named as the step budget, got {:?}",
        message
    );
    assert!(
        !message.contains("iterations reached"),
        "the per-loop cap is a million turns away and must not be what stopped it, got {:?}",
        message
    );
}

/// A program that gets something wrong is not a resource limit, even though the
/// two share a `label()`. This is the question `might fail` asks of a failure, so
/// it is pinned from both sides: the predicate on a program error, and on each
/// of the three guards.
#[test]
fn edge_a_program_failure_is_not_a_resource_limit() {
    let mut vm = Vm::new();
    let program_failure = vm
        .run(&parse("say undeclared_name\n"))
        .expect_err("reading an undeclared variable must fail");
    assert!(
        !program_failure.is_resource_limit(),
        "a program's own expression going wrong is not the host stopping it: {:?}",
        program_failure
    );

    let cases: [(&str, Vm, &str); 3] = [
        (
            "the iteration cap",
            Vm::with_max_iterations(5),
            "set n to 0\nwhile 1 is 1\n    set n to n + 1\nend",
        ),
        (
            "the step budget",
            Vm::with_max_steps(5),
            "set n to 0\nwhile 1 is 1\n    set n to n + 1\nend",
        ),
        (
            "the call-depth limit",
            Vm::with_max_call_depth(5),
            "to boom(n)\n    boom(n + 1)\nend\nboom(0)\n",
        ),
    ];

    for (name, mut vm, source) in cases {
        let error = vm
            .run(&parse(source))
            .expect_err(&format!("{} must stop this program", name));
        assert!(
            error.is_resource_limit(),
            "{} must report itself as a resource limit, got {:?}",
            name,
            error
        );
        // A limit renders as a `RuntimeError`, so a caller that reports by label
        // says the same thing it always did.
        assert_eq!(
            error.label(),
            "RuntimeError",
            "{} renders as a RuntimeError, got {}",
            name,
            error
        );
    }
}

// ---------------------------------------------------------------------------
// The published limits
// ---------------------------------------------------------------------------

/// Both defaults are finite, positive numbers an operator can read, rather than
/// a magic constant buried in a loop body, and the program-wide budget is larger
/// than one loop's cap so the budget never stops a single legal loop.
#[test]
fn published_limits_are_finite_and_positive() {
    let iterations = redblue::resolve_max_iterations_from(None);
    let steps = redblue::resolve_max_steps_from(None);

    assert!(
        iterations > 0,
        "the default per-loop cap must be a real bound, got {}",
        iterations
    );
    assert!(
        steps > iterations,
        "the step budget ({}) must be larger than one loop's cap ({}), or the \
         budget would stop a loop that is inside its own limit",
        steps,
        iterations
    );
}

/// A limit of zero would make every loop illegal, which is never what an
/// operator means, so a zero or non-numeric setting falls back to the default.
#[test]
fn a_zero_limit_falls_back_to_the_default() {
    assert_eq!(
        redblue::resolve_max_iterations_from(Some(0)),
        MAX_ITERATIONS,
        "a zero cap must not be honoured"
    );
    assert_eq!(
        redblue::resolve_max_iterations_from(Some(42)),
        42,
        "a positive cap must be honoured"
    );
    assert_eq!(
        redblue::resolve_max_steps_from(Some(0)),
        MAX_STEPS,
        "a zero budget must not be honoured"
    );
}

/// Every example the repository ships must still fit inside the published
/// limits, or the bound would reject programs the language itself documents.
///
/// `modules/` is walked too: a module file is a program the loader runs, and
/// `modules/MathUtils.rb` used to be left out because its `constant`
/// declarations did not parse.
#[test]
fn shipped_examples_fit_inside_the_published_limits() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut checked = 0;

    // Sorted so that a failure names the same file every run.
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for dir in ["examples", "modules"] {
        let entries = std::fs::read_dir(root.join(dir))
            .unwrap_or_else(|e| panic!("{dir}/ should be readable: {e}"));
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("rb") {
                files.push(path);
            }
        }
    }
    files.sort();

    for path in files {
        let source = std::fs::read_to_string(&path).expect("example should be readable");
        let program = parse(&source);
        let mut vm = Vm::new();
        vm.run(&program).unwrap_or_else(|error| {
            panic!(
                "{} must run inside the published limits, failed with {:?}",
                path.display(),
                error
            )
        });
        checked += 1;
    }

    assert!(checked > 0, "the repository ships no examples to check");
}

// ---------------------------------------------------------------------------
// edge: counts at the numeric edges
// ---------------------------------------------------------------------------

/// Edge: a count beyond `i64`, and one beyond any representable number, must be
/// a clean iteration-cap error. Before the cap these were `as i64` saturations
/// fed into an unbounded loop, so the number's size decided only how long the
/// program hung.
#[test]
fn edge_count_beyond_i64_is_a_clean_error_not_a_panic() {
    for count in ["99999999999999999999", "1e300"] {
        let source = format!(
            "set n to 0\nrepeat {} times\n    set n to n + 1\nend",
            count
        );

        let error = run_capped(&source, 100)
            .expect_err("a count past i64 must be bounded, not hang or panic");
        assert!(
            matches!(error, Error::Limit(..)),
            "count {} produced {:?}, which is not a clean bounded error",
            count,
            error
        );
    }
}

/// Edge: a fractional count truncates to zero iterations and is not an error.
/// The negative direction of the same boundary: `0..-5` is empty, not a run of
/// five backwards.
///
/// The variable the body would have changed is the last statement, so the run
/// answers the count of turns taken: zero. A count of `0.5` that ran one turn
/// would leave the variable at `1`, and the answer would say so.
#[test]
fn edge_fractional_and_negative_counts_run_zero_times() {
    for count in ["0.5", "0", "-5"] {
        let source = format!(
            "set n to 0\nrepeat {} times\n    set n to n + 1\nend\nn",
            count
        );

        let value = run_capped(&source, 5)
            .unwrap_or_else(|error| panic!("count {} must run zero times: {:?}", count, error));
        assert_eq!(
            value,
            redblue::Value::Number(0.0),
            "count {} must run zero turns, not one",
            count
        );
    }
}

/// Edge: a count that is not a number is not a loop at all. This is the
/// pre-existing behaviour and the cap must not change it into an error or a
/// hang.
///
/// The literal `never` in the body is what makes the assertion possible: without
/// a line only this run could print, "did not run" and "ran and said nothing" are
/// the same observation, and a loop that ran its body zero times out of luck would
/// pass. Reading the output is the difference between a reachability check and a
/// claim about what the loop did.
#[test]
fn edge_type_mismatch_count_is_not_a_loop() {
    let mut vm = Vm::with_max_iterations(5);

    vm.run(&parse("repeat \"five\" times\n    say \"never\"\nend"))
        .expect("a text count is not a number, so the loop does not run");
    assert_eq!(
        vm.take_output(),
        Vec::<String>::new(),
        "a text count must not run the loop body, and `never` is what would say so"
    );
}

/// Edge: `for each` over something that is not a list is refused instead of
/// running zero times, so the body cannot be reached either way. The refusal is
/// a clean `Runtime` error and cannot be made into a hang by the iteration cap.
#[test]
fn edge_type_mismatch_iterable_is_refused() {
    let mut vm = Vm::with_max_iterations(5);

    let error = vm
        .run(&parse("for each x in 5\n    say \"never\"\nend"))
        .expect_err("a number is not a list, so the iterable must be refused");
    match error {
        Error::Runtime(message, _) => {
            assert!(
                message.contains("for each"),
                "the refusal must name `for each`, got {message:?}"
            );
            assert!(
                message.contains("number"),
                "the refusal must name the type `number`, got {message:?}"
            );
        }
        other => panic!("a non-list iterable must be a clean runtime error, got {other:?}"),
    }
    assert_eq!(
        vm.take_output(),
        Vec::<String>::new(),
        "the body must not run, and `never` is what would say so"
    );
}

/// A loop that runs must run **every** turn: the counterpart to the two tests
/// above, which pin the zero-turn case.
///
/// Three turns of `repeat`, one line each, in order. A cap that stopped the loop
/// after one turn, or that skipped a turn, or that ran it once too many, changes
/// one of these three lines and fails — where the `never` tests could not tell a
/// loop that ran nothing from a loop that was never reached.
#[test]
fn edge_a_loop_that_does_run_prints_one_line_per_turn_in_order() {
    let mut vm = Vm::with_max_iterations(5);

    vm.run(&parse(
        "set n to 0\nrepeat 3 times\n    set n to n + 1\n    say n\nend",
    ))
    .expect("three turns is inside a cap of five");
    assert_eq!(
        vm.take_output(),
        vec!["1".to_string(), "2".to_string(), "3".to_string()],
        "three turns must print 1, 2, 3 — one line per turn, in order"
    );
}

/// A loop with nothing to print prints nothing, and that is not the same as a
/// loop that did not run.
///
/// The empty-output row in its own right: `take_output` hands back an empty
/// `Vec` for "the body ran and said nothing" and for "the body never ran", so a
/// test that only checked emptiness could pass on a loop that had been skipped.
/// This one proves the loop ran by counting it, and then proves that the count is
/// what it is.
#[test]
fn edge_a_loop_whose_body_says_nothing_still_runs_every_turn() {
    // The first program says what the loop did: the body says nothing, and the
    // count the loop reached is printed after it.
    let mut vm = Vm::with_max_iterations(5);

    vm.run(&parse(
        "set n to 0\nrepeat 4 times\n    set n to n + 1\nend\nsay n",
    ))
    .expect("four turns is inside a cap of five");
    assert_eq!(
        vm.take_output(),
        vec!["4".to_string()],
        "the body said nothing, but the loop still ran all four turns"
    );

    // The second program is the same loop and nothing else, so the program
    // *ends on the loop*: the value the run hands back is the loop's own value
    // and not the value of whatever statement followed it. A loop statement is
    // worth `nothing` — not the count it reached, and not the value of a
    // statement after it — so this pins that, and a loop that began answering
    // with something else would be a change in the language's shape rather than
    // in its numbers.
    let mut vm = Vm::with_max_iterations(5);

    let outcome = vm
        .run(&parse(
            "set n to 0\nrepeat 4 times\n    set n to n + 1\nend",
        ))
        .expect("four turns is inside a cap of five");
    assert_eq!(
        outcome,
        redblue::Value::Nothing(),
        "a loop statement is worth nothing"
    );
}

/// Edge: a loop nested inside a function that a loop calls is still bounded.
/// The function's own loop gets a fresh counter per call, so what stops the
/// whole program is the step budget — the case the per-loop cap alone misses.
#[test]
fn edge_nested_recursion_is_bounded_by_the_step_budget() {
    let source = concat!(
        "to spin()\n",
        "    set i to 0\n",
        "    while i is not 100000\n",
        "        set i to i + 1\n",
        "    end\n",
        "end\n",
        "for each x in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]\n",
        "    spin()\n",
        "end\n",
    );

    let mut vm = Vm::with_max_steps(2_000);
    let error = vm
        .run(&parse(source))
        .expect_err("ten calls to an endless loop must be bounded");

    let message = limit_message(&error);
    assert!(
        message.contains("2000"),
        "the step budget must be what stops the program, got {:?}",
        message
    );
}

/// Edge: deeply nested loops terminate. Nesting multiplies iterations, so the
/// body is counted so the total stays small enough to finish: sixteen levels of
/// a two-iteration loop is 2^16 inner executions, all inside every cap.
#[test]
fn edge_deeply_nested_loops_terminate() {
    let depth = 16;
    let mut source = String::from("set n to 0\n");
    for _ in 0..depth {
        source.push_str("repeat 2 times\n");
    }
    source.push_str("set n to n + 1\n");
    for _ in 0..depth {
        source.push_str("end\n");
    }
    source.push_str("say n\n");

    let mut vm = Vm::with_max_iterations(5);
    vm.run(&parse(&source)).unwrap_or_else(|error| {
        panic!(
            "{} levels of a 2-iteration loop is inside every cap, failed with {:?}",
            depth, error
        )
    });
    // 2^16 = 65536 turns of the innermost statement. The count is what makes this
    // a test of nesting rather than a test of "it stopped": a nesting bug that ran
    // 2^15 times, or that ran the whole thing twice, prints a different number.
    assert_eq!(
        vm.take_output(),
        vec!["65536".to_string()],
        "{} levels of a 2-iteration loop must run 2^{} turns exactly",
        depth,
        depth
    );
}

// ---------------------------------------------------------------------------
// edge: the count of a `repeat`, read as turns
// ---------------------------------------------------------------------------

/// Edge: the count is the number of *whole* turns before the fraction, and a
/// `break` in that body leaves it there. `repeat 2.5 times` is two turns, so the
/// body runs once and prints one value; the third turn the fraction asks about
/// does not exist.
#[test]
fn edge_a_fractional_count_is_its_whole_turns_and_a_break_leaves_one_of_them() {
    let source = concat!(
        "repeat 2.5 times\n",
        "    say \"turn\"\n",
        "    break\n",
        "end\n",
    );

    let mut vm = Vm::new();
    vm.run(&parse(source))
        .expect("a fractional count must not fail the program");

    assert_eq!(
        vm.take_output(),
        vec!["turn".to_string()],
        "2.5 turns is two whole turns, and the break leaves the first"
    );
}

/// Edge: a negative count runs no turns at all, and a `break` written in that
/// body is never raised — a loop whose body cannot run cannot report that a
/// `break` was found outside a loop. The magnitude makes no difference: a count
/// of `-1e300` has no turn before the first one to count back to either.
#[test]
fn edge_a_negative_count_runs_no_turns_and_raises_no_break() {
    for count in ["-5", "-0.5", "-1e300"] {
        let source = format!(
            "set n to 0\nrepeat {count} times\n    set n to n + 1\n    say n\n    break\nend\nsay n\n"
        );

        let mut vm = Vm::new();
        vm.run(&parse(&source)).unwrap_or_else(|error| {
            panic!(
                "count {} must run no turns without failing: {:?}",
                count, error
            )
        });
        assert_eq!(
            vm.take_output(),
            vec!["0".to_string()],
            "count {} must leave the statement after the loop as the only thing printed",
            count
        );
    }
}
