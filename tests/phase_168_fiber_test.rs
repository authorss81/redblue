//! Phase 168 — cooperative fiber primitives `fiber.spawn`, `fiber.yield` and
//! `fiber.resume`. Both engines must agree: deterministic interleaving of
//! suspended fibers, local state preserved across yields, nested yields through
//! ordinary function calls, refused finished/invalid handles, and unhandled
//! failures delivered to the joiner as catchable errors.

use redblue::bytecode::vm::BytecodeVm;

fn parse(source: &str) -> Result<redblue::parser::Program, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| format!("{e:?}"))?;
    redblue::parser::parse(tokens).map_err(|e| format!("{e:?}"))
}

fn walker_output(source: &str) -> Result<Vec<String>, String> {
    let program = parse(source)?;
    let (mut vm, outcome) = redblue::run_isolated(&program);
    outcome.map_err(|e| e.to_string())?;
    Ok(vm.take_output())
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

/// Runs a program without flushing its `say` lines to stdout, for tests that
/// deliberately fill the multi-megabyte output limit.
fn both_output_quiet(source: &str) -> (Vec<String>, String) {
    let program = parse(source).expect("source should parse");
    let mut walker = redblue::Vm::new();
    let walked_result = walker
        .run_quietly(&program)
        .unwrap_or_else(|error| panic!("walker failed: {error}\n{source}"));
    let walked_output = walker.take_output();

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vmmed_result = vm
        .run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM failed: {error}\n{source}"));
    let vmmed_output = vm.take_output();

    assert_eq!(
        walked_output, vmmed_output,
        "the two engines must agree on the buffered output"
    );
    assert_eq!(
        walked_result.to_string(),
        vmmed_result.to_string(),
        "the two engines must agree on the program result"
    );
    (walked_output, walked_result.to_string())
}

fn both_error_quiet(source: &str) -> String {
    let program = parse(source).expect("source should parse");
    let mut walker = redblue::Vm::new();
    let walked = walker
        .run_quietly(&program)
        .expect_err("the tree-walking engine must refuse the program")
        .to_string();

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vmmed = vm
        .run(&chunk)
        .expect_err("the bytecode VM must refuse the program")
        .to_string();
    assert_eq!(
        walked, vmmed,
        "the two engines must refuse with the same message"
    );
    walked
}

#[test]
fn fibers_interleave_deterministically_and_preserve_locals() {
    let source = r#"
to counter(label, n)
  say label + ":" + to_text(n)
  fiber.yield(n)
  set n to n + 4
  say label + ":" + to_text(n)
  fiber.yield(n)
  set n to n * 2
  say label + ":" + to_text(n)
  give back n
end

set a to fiber.spawn(counter, "a", 1)
set b to fiber.spawn(counter, "b", 1)
say "resume a -> " + to_text(fiber.resume(a))
say "resume b -> " + to_text(fiber.resume(b))
say "resume a -> " + to_text(fiber.resume(a))
say "resume b -> " + to_text(fiber.resume(b))
say "finish a -> " + to_text(fiber.resume(a))
say "finish b -> " + to_text(fiber.resume(b))
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "a:1",
            "resume a -> 1",
            "b:1",
            "resume b -> 1",
            "a:5",
            "resume a -> 5",
            "b:5",
            "resume b -> 5",
            "a:10",
            "finish a -> 10",
            "b:10",
            "finish b -> 10",
        ]
    );
}

#[test]
fn edge_resuming_finished_fiber_is_refused() {
    let source = r#"
set f to fiber.spawn(to ()
  give back "done"
end)
say fiber.resume(f)
say fiber.resume(f)
"#;
    let message = both_error(source);
    assert!(
        message.contains("finished"),
        "resuming a finished fiber must name the finished state, got: {message}"
    );

    // A fiber with no yields is finished after its first resume too.
    let second = r#"
set f to fiber.spawn(to () give back 1 end)
say fiber.resume(f)
set g to fiber.resume(f)
"#;
    let message = both_error(second);
    assert!(
        message.contains("finished"),
        "a fiber that completed on resume 1 is finished for resume 2, got: {message}"
    );
}

#[test]
fn edge_nested_yields_preserve_outer_and_inner_frames() {
    let source = r#"
to inner(start)
  set inner_local to start + 1
  set got to fiber.yield(inner_local)
  give back inner_local + got
end

to outer(base)
  set outer_local to base
  set inner_result to inner(10)
  set jumped to fiber.yield(outer_local + inner_result)
  give back outer_local + jumped
end

set f to fiber.spawn(outer, 100)
say "y1 " + to_text(fiber.resume(f))
say "y2 " + to_text(fiber.resume(f, 5))
say "done " + to_text(fiber.resume(f, 7))
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["y1 11", "y2 116", "done 107"],
        "nested yields must resume with the supplied values and preserve locals"
    );
}

#[test]
fn edge_unhandled_fiber_error_propagates_to_joiner_as_runtime_error() {
    let source = r#"
set f to fiber.spawn(to ()
  fiber.yield(1)
  give back 1 / 0
end)
say "first " + to_text(fiber.resume(f))
try
  fiber.resume(f)
  say "not reached"
catch error of Runtime
  say "caught " + error.kind
  say "before "
  say error.message
end
say "after"
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "first 1",
            "caught Runtime",
            "before ",
            "Division by zero",
            "after",
        ],
        "an unhandled fiber error must be catchable by the joiner"
    );

    let uncaught = "set f to fiber.spawn(to () give back 1 / 0 end)\nsay fiber.resume(f)\n";
    let message = both_error(uncaught);
    assert!(
        message.contains("division") || message.contains("zero"),
        "the joiner must see the fiber's runtime failure, got: {message}"
    );
}

#[test]
fn edge_bounded_stack_limit_in_fiber_is_catchable() {
    let source = r#"
to recurse(n)
  give back recurse(n + 1)
end

set f to fiber.spawn(to () give back recurse(0) end)
try
  fiber.resume(f)
  say "no error"
catch error of Limit
  say error.kind
end
say "survived"
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["Limit", "survived"],
        "a recursive fiber must hit the call-depth limit cleanly"
    );
}

#[test]
fn edge_yield_outside_fiber_and_bad_handles_are_refused() {
    let yield_outside = both_error("say fiber.yield(1)\n");
    assert!(
        yield_outside.contains("fiber.yield can only be called inside a fiber"),
        "yielding outside a fiber must name the yield restriction, got: {yield_outside}"
    );

    let spawn_number = both_error("say fiber.spawn(42)\n");
    assert!(
        spawn_number.contains("fiber.spawn requires a function"),
        "spawning a non-function must name the missing function, got: {spawn_number}"
    );

    for source in [
        "say fiber.resume(42)\n",
        "say fiber.resume({fiber: 1})\n",
        "say fiber.resume({__fiber_handle: 0})\n",
    ] {
        let message = both_error(source);
        assert!(
            message.contains("fiber.resume requires a fiber handle"),
            "resuming a non-handle must be refused as such for {source}, got: {message}"
        );
    }
}

#[test]
fn edge_empty_yield_and_unicode_values_survive_resume() {
    let source = r#"
set f to fiber.spawn(to ()
  set got to fiber.yield()
  give back "héllo " + got
end)
say fiber.resume(f)
say fiber.resume(f, "世界")
"#;
    let output = both_output(source);
    assert_eq!(output, vec!["nothing", "héllo 世界"]);
}

#[test]
fn edge_fiber_arity_and_unknown_members_are_refused() {
    let spawn_no_args = both_error("say fiber.spawn()\n");
    assert!(
        spawn_no_args.contains("fiber.spawn requires a function"),
        "spawning with no arguments must name the missing function, got: {spawn_no_args}"
    );

    let yield_two = both_error("say fiber.yield(1, 2)\n");
    assert!(
        yield_two.contains("fiber.yield expects at most one value"),
        "yielding two values must be refused by arity, got: {yield_two}"
    );

    let resume_three =
        both_error("set f to fiber.spawn(to () give back 1 end)\nsay fiber.resume(f, 1, 2)\n");
    assert!(
        resume_three.contains("fiber.resume expects a handle and an optional value"),
        "resuming with two payloads must be refused by arity, got: {resume_three}"
    );

    let unknown = both_error("say fiber.missing()\n");
    assert!(
        unknown.contains("missing") && unknown.contains("fiber"),
        "an unknown fiber member must name the member and module, got: {unknown}"
    );
}

#[test]
fn edge_declared_fiber_module_takes_precedence() {
    let source = r#"
module fiber
  to spawn(n)
    give back "declared " + to_text(n)
  end
  to custom()
    give back "custom"
  end
  export all
end
say fiber.spawn(5)
say fiber.custom()
"#;
    let program = parse(source).expect("declared module should parse");
    redblue::analyzer::analyze(&program)
        .expect("a declared fiber module must analyze as a bound module name");
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["declared 5", "custom"],
        "a program-declared `fiber` module must shadow the built-in fiber primitive"
    );
}

#[test]
fn edge_analyzer_accepts_primitive_fiber_and_refuses_unknown_modules() {
    let builtin = parse("say fiber.spawn(to () give back 1 end)\n")
        .expect("primitive fiber program should parse");
    redblue::analyzer::analyze(&builtin)
        .expect("the built-in `fiber` module must be accepted as a module receiver");

    let unknown = parse("say no_such_module.call()\n").expect("unknown receiver should parse");
    let error = redblue::analyzer::analyze(&unknown)
        .expect_err("a receiver that is neither bound nor a module must still be refused");
    assert!(
        error.to_string().contains("no_such_module"),
        "the analyzer must still name an unknown module receiver, got: {error}"
    );
}

#[test]
fn edge_fiber_output_interleaves_with_resume_order() {
    let source = r#"
set f to fiber.spawn(to ()
  say "start"
  fiber.yield("mid")
  say "worker end"
  give back "done"
end)
say "before"
say "got " + to_text(fiber.resume(f))
say "between"
say "got " + to_text(fiber.resume(f))
say "after"
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "before",
            "start",
            "got mid",
            "between",
            "worker end",
            "got done",
            "after",
        ],
        "fiber output must appear at the resume that produced it"
    );
}

#[test]
fn edge_fiber_handle_display_is_deterministic_across_vms() {
    let source = r#"
set f to fiber.spawn(to () give back 1 end)
say f
say fiber.resume(f)
"#;
    let first = both_output(source);
    let second = both_output(source);
    assert_eq!(
        first,
        vec!["{__fiber_handle: <object>}", "1"],
        "printing a fiber handle must not leak a process-wide counter"
    );
    assert_eq!(
        first, second,
        "two programs run in the same process must print the same handle form"
    );
}

#[test]
fn edge_fiber_output_limit_across_yields() {
    let uncaught = r#"
set line to text.pad("x", 1000000, "x")
say line
say line
say line
set f to fiber.spawn(to ()
  repeat 2 times
    say line
    fiber.yield("y")
  end
  give back "done"
end)
set first to fiber.resume(f)
set second to fiber.resume(f)
"#;
    let message = both_error_quiet(uncaught);
    assert!(
        message.contains("Output past the limit")
            && message.contains(&redblue::wasm::MAX_OUTPUT_BYTES.to_string()),
        "output from a fiber across yields must be charged to the joiner's running limit, got: {message}"
    );

    let caught = r#"
set line to text.pad("x", 1000000, "x")
say line
say line
say line
set f to fiber.spawn(to ()
  repeat 2 times
    say line
    fiber.yield("y")
  end
  give back "done"
end)
set caught to "none"
try
  set first to fiber.resume(f)
  set second to fiber.resume(f)
catch error of Limit
  set caught to error.kind + ":" + error.message
end
give back caught
"#;
    let (output, result) = both_output_quiet(caught);
    assert!(
        result.starts_with("Limit:Output past the limit")
            && result.contains(&redblue::wasm::MAX_OUTPUT_BYTES.to_string()),
        "the joiner must catch the across-yield overflow as a Limit error, got: {result}"
    );
    assert_eq!(
        output.len(),
        4,
        "the line that overflowed the budget must not be pushed, got {} buffered lines",
        output.len()
    );
    assert!(
        output.iter().all(|line| line.len() == 1_000_000),
        "the buffered lines must all be complete lines already under the limit"
    );
}

#[test]
fn edge_readable_marker_cannot_retarget_a_handle() {
    let source = r#"
set first to fiber.spawn(to () give back "one" end)
set second to fiber.spawn(to () give back "two" end)
set marker to first.__fiber_handle
set marker.id to 1
set forged to {__fiber_handle: marker}
say fiber.resume(forged)
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["one"],
        "writing fields on a copied marker must not retarget the handle to another fiber"
    );
}

#[test]
fn edge_many_unresumed_fibers_are_bounded() {
    let source = r#"
set spawned to 0
try
  repeat 100 times
    set f to fiber.spawn(to () give back 1 end)
    set spawned to spawned + 1
  end
  say "unbounded"
catch error of Limit
  say "limit"
end
say spawned
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["limit", "16"],
        "spawning fibers whose handles are discarded must stop cleanly at the live-fiber cap"
    );
}

#[test]
fn edge_fiber_global_updates_are_visible_between_resumes() {
    let source = r#"
set shared to 1
set f to fiber.spawn(to ()
  say "worker sees " + to_text(shared)
  set shared to shared + 10
  fiber.yield(shared)
  say "worker after " + to_text(shared)
  give back shared
end)
say "joiner before " + to_text(shared)
say "yielded " + to_text(fiber.resume(f))
say "joiner mid " + to_text(shared)
set shared to shared + 100
say "final " + to_text(fiber.resume(f))
say "joiner end " + to_text(shared)
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "joiner before 1",
            "worker sees 1",
            "yielded 11",
            "joiner mid 11",
            "worker after 111",
            "final 111",
            "joiner end 111",
        ],
        "global state must flow between the fiber and its joiner at each resume"
    );
}

#[test]
fn edge_fiber_error_after_yield_finishes_the_fiber() {
    let source = r#"
set f to fiber.spawn(to ()
  fiber.yield("paused")
  give back 1 / 0
end)
say "yield " + to_text(fiber.resume(f))
try
  fiber.resume(f)
  say "unreachable"
catch error of Runtime
  say "caught " + error.kind
end
try
  fiber.resume(f)
  say "unreachable2"
catch error of Runtime
  say "after " + error.kind
end
say "done"
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["yield paused", "caught Runtime", "after Runtime", "done"],
        "a fiber that failed must be remembered as finished for the joiner"
    );
}

#[test]
fn edge_fiber_payloads_and_nested_spawns_keep_local_state() {
    let source = r#"
set outer to fiber.spawn(to (prefix)
  set local to prefix + ":"
  set child to fiber.spawn(to (tag)
    set seen to fiber.yield(tag + " start")
    give back tag + " got " + seen
  end, "child")
  set inner_first to fiber.resume(child)
  set inner_done to fiber.resume(child, "αβ")
  set waited to fiber.yield(local + inner_first)
  give back local + inner_done + ":" + waited
end, "outer")
say fiber.resume(outer)
say fiber.resume(outer, "done")
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["outer:child start", "outer:child got αβ:done"],
        "nested spawns must share the budget and preserve outer and inner locals"
    );
}

#[test]
fn edge_fiber_spawn_type_and_resume_arity_failures_are_errors() {
    let bad_spawn = "set f to fiber.spawn(42)\n";
    let program = parse(bad_spawn).expect("non-function spawn should parse");
    let walked = redblue::run_isolated(&program).1;
    assert!(
        walked.is_err(),
        "spawning a number must fail instead of panicking: {walked:?}"
    );
    let message = both_error(bad_spawn);
    assert!(
        message.contains("fiber.spawn") && message.contains("function"),
        "a non-function spawn must name the function requirement, got: {message}"
    );

    let too_many = r#"
set f to fiber.spawn(to () give back 1 end)
say fiber.resume(f, 1, 2)
"#;
    let message = both_error(too_many);
    assert!(
        message.contains("fiber.resume") && message.contains("argument"),
        "extra resume arguments must be refused by arity, got: {message}"
    );
}

/// Runs `source` on both engines with explicit iteration and step limits and
/// returns each engine's output or refusal message.
fn both_with_limits(
    source: &str,
    max_iterations: usize,
    max_steps: usize,
) -> (Result<Vec<String>, String>, Result<Vec<String>, String>) {
    let program = parse(source).expect("source should parse");

    let mut walker = redblue::Vm::with_limits(max_iterations, max_steps);
    let walked = match walker.run_quietly(&program) {
        Ok(_) => Ok(walker.take_output()),
        Err(error) => Err(error.to_string()),
    };

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_echo(false);
    let vmmed = match vm.run(&chunk) {
        Ok(_) => Ok(vm.take_output()),
        Err(error) => Err(error.to_string()),
    };

    (walked, vmmed)
}

#[test]
fn edge_fiber_worker_steps_are_charged_to_shared_budget() {
    let source = r#"
set f to fiber.spawn(to ()
  set n to 0
  repeat 4 times
    set n to n + 1
  end
  give back n
end)
say fiber.resume(f)
"#;
    let (walked, vmmed) = both_with_limits(source, 1_000, 100);
    assert_eq!(
        walked.as_deref(),
        Ok(&["4".to_string()][..]),
        "a fiber under a generous budget must finish with 4, got {walked:?}"
    );
    assert_eq!(
        vmmed, walked,
        "both engines must agree under a generous step budget"
    );

    // The worker needs 11 statements and the joiner 2; a budget of 12 fits
    // either side alone but not the shared program.
    let (walked, vmmed) = both_with_limits(source, 1_000, 12);
    let walked_error =
        walked.expect_err("the worker's steps must count against the joiner's budget");
    let vmmed_error =
        vmmed.expect_err("the bytecode worker's steps must count against the joiner's budget");
    assert_eq!(
        walked_error, vmmed_error,
        "both engines must report the same shared step-budget refusal"
    );
    assert!(
        walked_error.contains("Step budget of 12"),
        "the refusal must name the shared step budget, got: {walked_error}"
    );
}

#[test]
fn edge_repeated_fiber_spawns_share_one_step_budget() {
    // Top-level spawn/resume pairs keep the failing statement at column one so
    // both engines report the same call-site span.
    let source = r#"
set f1 to fiber.spawn(to ()
  set n to 0
  repeat 4 times
    set n to n + 1
  end
  give back n
end)
set total to fiber.resume(f1)
set f2 to fiber.spawn(to ()
  set n to 0
  repeat 4 times
    set n to n + 1
  end
  give back n
end)
set total to total + fiber.resume(f2)
say total
"#;
    let (walked, vmmed) = both_with_limits(source, 1_000, 100);
    assert_eq!(
        walked.as_deref(),
        Ok(&["8".to_string()][..]),
        "two fibers under a generous budget must sum to 8, got {walked:?}"
    );
    assert_eq!(vmmed, walked);

    // A budget of 20 covers either side alone but not both fibers together, so
    // a fresh per-fiber budget would wrongly pass.
    let (walked, vmmed) = both_with_limits(source, 1_000, 20);
    let walked_error = walked.expect_err("each spawned fiber must share the joiner's budget");
    let vmmed_error = vmmed.expect_err("each bytecode fiber must share the joiner's budget");
    assert_eq!(walked_error, vmmed_error);
    assert!(
        walked_error.contains("Step budget of 20"),
        "repeated spawns must report the shared step budget, got: {walked_error}"
    );
}

#[test]
fn edge_fiber_yield_inside_higher_order_map_resumes_both_engines() {
    let source = r#"
set f to fiber.spawn(to ()
  give back [1, 2].map(to (x)
    give back fiber.yield(x * 10)
  end)
end)
say fiber.resume(f)
say fiber.resume(f, 5)
say fiber.resume(f, 6)
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["10", "20", "[5, 6]"],
        "a yield inside a frame-driven map callback must suspend and resume like the tree-walker, got {output:?}"
    );
}

#[test]
fn edge_yield_inside_catch_and_finally_is_refused_in_both_engines() {
    let catch_source = r#"
set f to fiber.spawn(to ()
  try
    set x to 1 / 0
  catch error of Runtime
    fiber.yield("catch")
  end
  give back 1
end)
say fiber.resume(f)
"#;
    let message = both_error(catch_source);
    assert!(
        message
            .contains("fiber.yield cannot be called inside a catch, finally, or imported module"),
        "yielding in a catch body must be refused by wording, got: {message}"
    );

    let finally_source = r#"
set f to fiber.spawn(to ()
  try
    set x to 1
  finally
    fiber.yield("finally")
  end
  give back 1
end)
say fiber.resume(f)
"#;
    let message = both_error(finally_source);
    assert!(
        message
            .contains("fiber.yield cannot be called inside a catch, finally, or imported module"),
        "yielding in a finally body must be refused by wording, got: {message}"
    );
}

/// A scratch module tree under `target/tmp/`, unique per process and call.
fn scratch_module_root(tag: &str, module: &str, source: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-168-fiber")
        .join(format!("{tag}-{}-{serial}", std::process::id()));
    let modules = root.join("modules");
    std::fs::create_dir_all(&modules).expect("scratch module directory should be creatable");
    std::fs::write(modules.join(format!("{module}.rbl")), source)
        .expect("scratch module should be writable");
    root
}

#[test]
fn edge_yield_inside_imported_module_is_refused_in_both_engines() {
    let root = scratch_module_root(
        "yield-module",
        "Yielding",
        "set yielded to fiber.yield(\"module\")\n",
    );
    let source = r#"
set f to fiber.spawn(to ()
  import Yielding
  give back "done"
end)
say fiber.resume(f)
"#;
    let program = parse(source).expect("source should parse");

    let mut walker = redblue::Vm::new_in(&root);
    let walked = walker
        .run_quietly(&program)
        .expect_err("yielding in an imported module must fail in the tree-walking engine")
        .to_string();

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new_in(&root);
    vm.set_echo(false);
    let vmmed = vm
        .run(&chunk)
        .expect_err("yielding in an imported module must fail in the bytecode VM")
        .to_string();

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        walked, vmmed,
        "both engines must refuse a yield inside an imported module the same way"
    );
    assert!(
        walked.contains("fiber.yield cannot be called inside a catch, finally, or imported module"),
        "the refusal must explain the nested module driver, got: {walked}"
    );
}

#[test]
fn edge_fiber_is_refused_by_core_profile_in_both_engines() {
    use std::path::Path;

    use redblue::stdlib::{profile_binds_module, profile_module_error, StdlibProfile};

    assert!(
        !profile_binds_module(StdlibProfile::Core, "fiber"),
        "the core profile must not bind the fiber primitive"
    );
    assert!(
        profile_binds_module(StdlibProfile::Full, "fiber"),
        "the full profile must bind the fiber primitive"
    );
    assert!(
        profile_module_error(StdlibProfile::Core, "fiber").is_some(),
        "the core profile must report the fiber module as withheld"
    );
    assert!(
        profile_module_error(StdlibProfile::Full, "fiber").is_none(),
        "the full profile must allow the fiber module"
    );

    let source = r#"
set f to fiber.spawn(to () give back 1 end)
say fiber.resume(f)
"#;
    let program = parse(source).expect("source should parse");

    let mut walker = redblue::Vm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
    let walked = walker
        .run_quietly(&program)
        .expect_err("the core profile must refuse fiber.spawn in the tree-walking engine")
        .to_string();

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
    vm.set_echo(false);
    let vmmed = vm
        .run(&chunk)
        .expect_err("the core profile must refuse fiber.spawn in the bytecode VM")
        .to_string();

    assert_eq!(
        walked, vmmed,
        "both engines must refuse fiber under the core profile with the same message"
    );
    assert!(
        walked.contains("fiber") && walked.contains("core"),
        "the profile refusal must name fiber and the core profile, got: {walked}"
    );

    let through_pipeline =
        redblue::run_source_in_with_profile(source, Path::new("."), StdlibProfile::Core)
            .expect_err("the whole pipeline must refuse fiber under the core profile")
            .to_string();
    assert!(
        through_pipeline.contains("fiber") && through_pipeline.contains("core"),
        "the pipeline refusal must name the withheld fiber module, got: {through_pipeline}"
    );
}

#[test]
fn edge_finished_fiber_refusal_survives_repeated_resume_attempts() {
    let source = r#"
set f to fiber.spawn(to () give back 1 end)
say fiber.resume(f)
try
  fiber.resume(f)
catch error of Runtime
  say "first " + error.message
end
try
  fiber.resume(f)
catch error of Runtime
  say "second " + error.message
end
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "1",
            "first fiber is finished and cannot be resumed",
            "second fiber is finished and cannot be resumed",
        ],
        "every later resume of a finished handle must still report it as finished"
    );
}

#[test]
fn edge_fiber_resume_without_handle_is_a_catchable_error() {
    let source = "say fiber.resume()\n";
    let program = parse(source).expect("zero-argument resume should parse");
    let (_, walked) = redblue::run_isolated(&program);
    assert!(
        walked.is_err(),
        "the tree-walking engine must refuse fiber.resume() without a handle: {walked:?}"
    );
    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vmmed = vm.run(&chunk);
    assert!(
        vmmed.is_err(),
        "the bytecode VM must refuse fiber.resume() without a handle: {vmmed:?}"
    );
    let message = both_error(source);
    assert!(
        message.contains("fiber.resume") && message.contains("argument"),
        "zero-argument resume must name the missing handle argument, got: {message}"
    );
}

#[test]
fn edge_fiber_finished_handles_do_not_affect_sibling_fibers() {
    let source = r#"
set a to fiber.spawn(to () give back "a" end)
set b to fiber.spawn(to ()
  set got to fiber.yield("b-ready")
  give back "b-" + got
end)
say fiber.resume(a)
say fiber.resume(b)
try
  fiber.resume(a)
catch error of Runtime
  say "a-finished"
end
say fiber.resume(b, "done")
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec!["a", "b-ready", "a-finished", "b-done"],
        "finishing one handle must not disturb a sibling fiber's suspended frame"
    );
}

#[test]
fn edge_fiber_yield_arity_error_inside_worker_reaches_joiner() {
    let source = r#"
set f to fiber.spawn(to ()
  fiber.yield(1, 2)
end)
say fiber.resume(f)
"#;
    let message = both_error(source);
    assert!(
        message.contains("fiber.yield expects at most one value"),
        "a yield arity failure inside a worker must surface at resume, got: {message}"
    );
}

#[test]
fn edge_fiber_marker_inspection_output_is_opaque_and_deterministic() {
    let source = r#"
set f to fiber.spawn(to () give back 1 end)
say type_of(f.__fiber_handle)
say f.__fiber_handle
say to_text(f.__fiber_handle)
say json.stringify({marker: f.__fiber_handle})
"#;
    let first = both_output(source);
    let second = both_output(source);
    assert_eq!(
        first,
        vec!["object", "<object>", "<object>", "{\"marker\": null}",],
        "a fiber marker must print as an opaque object, never its internal tag"
    );
    assert_eq!(
        first, second,
        "two programs run in the same process must render the marker identically"
    );
    assert!(
        first
            .iter()
            .all(|line| !line.contains("__fiber_handle_marker")),
        "the handle's internal marker name must not reach program output: {first:?}"
    );
}
