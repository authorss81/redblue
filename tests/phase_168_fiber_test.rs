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
    let walked = walker_output(source)
        .expect_err("the tree-walking engine must refuse the program");
    let vmmed = vm_output(source).expect_err("the bytecode VM must refuse the program");
    assert_eq!(
        walked, vmmed,
        "the two engines must refuse with the same message"
    );
    walked
}

#[test]
fn fibers_interleave_deterministically_and_preserve_locals() {
    let source = r#"
to counter(label)
  set n to 1
  say label + ":" + to_text(n)
  fiber.yield(n)
  set n to n + 4
  say label + ":" + to_text(n)
  fiber.yield(n)
  set n to n * 2
  say label + ":" + to_text(n)
  give back n
end

set a to fiber.spawn(counter, "a")
set b to fiber.spawn(counter, "b")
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
        vec!["y1 11", "y2 105", "done 107"],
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
catch error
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
catch error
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
    let messages = [
        both_error("say fiber.yield(1)\n"),
        both_error("say fiber.spawn(42)\n"),
        both_error("say fiber.resume(42)\n"),
        both_error("say fiber.resume({\"fiber\": 1})\n"),
    ];
    for message in &messages {
        assert!(
            message.to_lowercase().contains("fiber"),
            "the refusal must name fiber, got: {message}"
        );
    }
    assert!(
        messages[0].to_lowercase().contains("yield"),
        "yielding outside a fiber must name yield, got: {}",
        messages[0]
    );
    assert!(
        messages[1].contains("function"),
        "spawning a non-function must name function, got: {}",
        messages[1]
    );
    assert!(
        messages[2].contains("handle") || messages[2].contains("fiber"),
        "resuming a non-handle must name the handle, got: {}",
        messages[2]
    );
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
