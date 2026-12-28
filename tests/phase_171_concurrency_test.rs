//! Phase 171 — structured parallel execution and safe channel primitives.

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
fn channel_send_receive_and_close_semantics() {
    let source = r#"
set c to channel.create()
channel.send(c, "first")
channel.send(c, 2)
say channel.receive(c)
say channel.receive(c)
channel.close(c)
say channel.receive(c)
"#;
    let message = both_error(source);
    assert!(
        message.to_lowercase().contains("closed"),
        "receiving from a closed drained channel must report it is closed, got: {message}"
    );

    let healthy = r#"
set c to channel.create()
channel.send(c, "first")
channel.send(c, 2)
say channel.receive(c)
say channel.receive(c)
channel.close(c)
"#;
    assert_eq!(both_output(healthy), vec!["first", "2"]);
}

#[test]
fn parallel_run_joins_children_and_aggregates_results_in_order() {
    let source = r#"
to first()
  say "first child"
  give back 10
end
to second()
  say "second child"
  give back 32
end

set from_list to parallel.run([first, second])
say to_text(from_list[0]) + "," + to_text(from_list[1])
set from_args to parallel.run(first, second)
say to_text(from_args[0]) + "," + to_text(from_args[1])
set single to parallel.run(first)
say to_text(single[0])
set empty to parallel.run([])
say to_text(length(empty))
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "first child",
            "second child",
            "10,32",
            "first child",
            "second child",
            "10,32",
            "first child",
            "10",
            "0",
        ],
        "parallel.run must join every child and preserve argument order"
    );
}

#[test]
fn parallel_channel_pipeline_shares_handles_across_tasks() {
    let source = r#"
set c to channel.create()
set producer to to ()
  channel.send(c, "héllo")
  channel.send(c, 42)
  channel.close(c)
  give back "sent"
end
set consumer to to ()
  set first to channel.receive(c)
  set second to channel.receive(c)
  give back first + ":" + to_text(second)
end

set results to parallel.run([producer, consumer])
say to_text(results[0])
say to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["sent", "héllo:42"],
        "channel handles must resolve across parallel child tasks"
    );
}

#[test]
fn edge_bounded_channel_backpressure_keeps_every_message() {
    let source = r#"
set c to channel.create(1)
set producer to to ()
  channel.send(c, "one")
  channel.send(c, "two")
  channel.send(c, "three")
  give back "produced"
end
set consumer to to ()
  time.sleep(0.05)
  set first to channel.receive(c)
  set second to channel.receive(c)
  set third to channel.receive(c)
  give back first + "," + second + "," + third
end

set results to parallel.run([producer, consumer])
say to_text(results[0])
say to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["produced", "one,two,three"],
        "a capacity-one channel must park and resume a producer without losing messages"
    );
}

#[test]
fn edge_first_child_error_propagates_after_siblings_finish() {
    let source = r#"
to first()
  say "first ran"
  time.sleep(0.02)
  give back 1 / 0
end

to second()
  say "second ran"
  give back channel.receive({})
end

try
  set results to parallel.run([first, second])
  say "unreachable"
catch error of Runtime
  say "caught " + error.kind
  say error.message
end
say "scope done"
"#;
    let output = both_output(source);
    assert_eq!(
        output,
        vec![
            "first ran",
            "second ran",
            "caught Runtime",
            "Division by zero",
            "scope done",
        ],
        "the first child's error must win only after every sibling has finished"
    );

    // The earlier child in argument order wins even when the later child fails
    // sooner, and the error is catchable by an enclosing try.
    let uncaught = r#"
to first()
  time.sleep(0.02)
  give back 1 / 0
end
to second()
  give back channel.receive({})
end
parallel.run([first, second])
"#;
    let message = both_error(uncaught);
    assert!(
        message.contains("Division by zero"),
        "the first child's error must be the reported one, got: {message}"
    );
}

#[test]
fn edge_channel_and_parallel_refuse_malformed_inputs() {
    let cases = [
        (
            "channel.create(0)\n",
            "whole capacity from 1",
            "a zero channel capacity must be refused",
        ),
        (
            "channel.create(2.5)\n",
            "whole capacity from 1",
            "a fractional channel capacity must be refused",
        ),
        (
            "channel.create(\"two\")\n",
            "whole capacity",
            "a non-numeric channel capacity must be refused",
        ),
        (
            "channel.send({}, 1)\n",
            "requires a channel handle",
            "a plain record must not be accepted as a channel handle",
        ),
        (
            "set c to channel.create()\nchannel.receive(c, 1)\n",
            "expects a channel handle",
            "channel.receive must refuse extra arguments",
        ),
        (
            "parallel.run(42)\n",
            "expects a list of functions or function arguments",
            "parallel.run must refuse a non-function input",
        ),
        (
            "to takes_one(n)\n  give back n\nend\nparallel.run(takes_one)\n",
            "expects zero-argument functions",
            "parallel.run must refuse functions with parameters",
        ),
        (
            "parallel.missing()\n",
            "has no function 'missing'",
            "an unknown parallel member must name the missing member",
        ),
        (
            "channel.missing()\n",
            "has no function 'missing'",
            "an unknown channel member must name the missing member",
        ),
    ];
    for (source, needle, why) in cases {
        let message = both_error(source);
        assert!(
            message.contains(needle),
            "{why}; expected {needle:?}, got: {message}"
        );
    }
}

#[test]
fn edge_channel_send_on_closed_is_idempotent_close_and_nested_values() {
    let send_closed = both_error(
        "set c to channel.create()\nchannel.close(c)\nchannel.close(c)\nchannel.send(c, 1)\n",
    );
    assert!(
        send_closed.contains("closed"),
        "sending on a closed channel must report the closed state, got: {send_closed}"
    );

    let nested = r#"
set c to channel.create()
set value to {nested: [1, 2, "世界"], empty: []}
channel.send(c, value)
channel.close(c)
set received to channel.receive(c)
say received.nested[2]
say to_text(length(received.empty))
say to_text(length(received.nested))
"#;
    assert_eq!(both_output(nested), vec!["世界", "0", "3"]);
}

#[test]
fn edge_channel_and_parallel_are_refused_by_core_profile() {
    use std::path::Path;

    use redblue::stdlib::{profile_binds_module, profile_module_error, StdlibProfile};

    for module in ["channel", "parallel"] {
        assert!(
            !profile_binds_module(StdlibProfile::Core, module),
            "the core profile must not bind {module}"
        );
        assert!(
            profile_binds_module(StdlibProfile::Full, module),
            "the full profile must bind {module}"
        );
        assert!(
            profile_module_error(StdlibProfile::Core, module).is_some(),
            "the core profile must report {module} as withheld"
        );
        assert!(
            profile_module_error(StdlibProfile::Full, module).is_none(),
            "the full profile must allow {module}"
        );
    }

    let channel_source = "set c to channel.create()\nchannel.send(c, 1)\n";
    let parallel_source = "parallel.run([])\n";
    for (name, source, needle) in [
        ("channel", channel_source, "channel"),
        ("parallel", parallel_source, "parallel"),
    ] {
        let program = parse(source).expect("source should parse");
        let mut walker = redblue::Vm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
        let walked = walker
            .run_quietly(&program)
            .expect_err("the core profile must refuse the primitive")
            .to_string();

        let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
        let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
        vm.set_echo(false);
        let vmmed = vm
            .run(&chunk)
            .expect_err("the core profile must refuse the primitive")
            .to_string();
        assert_eq!(
            walked, vmmed,
            "both engines must refuse {name} under the core profile identically"
        );
        assert!(
            walked.contains(needle) && walked.contains("core"),
            "the profile refusal must name {name} and the core profile, got: {walked}"
        );
    }
}

#[test]
fn edge_parallel_children_share_one_step_budget() {
    let source = r#"
set a to to ()
  set n to 0
  repeat 4 times
    set n to n + 1
  end
  give back n
end
set b to to ()
  set n to 0
  repeat 4 times
    set n to n + 1
  end
  give back n
end
parallel.run([a, b])
"#;
    let generous = both_with_limits(source, 1_000, 1_000);
    assert_eq!(generous.0, Ok(Vec::new()));
    assert_eq!(generous.1, generous.0);

    let (walked, vmmed) = both_with_limits(source, 1_000, 20);
    let walked_error = walked.expect_err("each child alone fits, together they exceed the budget");
    let vmmed_error = vmmed.expect_err("each bytecode child alone fits, together they exceed");
    assert_eq!(
        walked_error, vmmed_error,
        "both engines must report the same shared step-budget refusal"
    );
    assert!(
        walked_error.contains("Step budget of 20"),
        "the refusal must name the shared budget, got: {walked_error}"
    );
}

#[test]
fn edge_parallel_output_limit_across_children_is_charged() {
    let source = r#"
set line to text.pad("x", 1000000, "x")
set first_child to to ()
  say line
  say line
  say line
  give back "first"
end
set second_child to to ()
  say line
  say line
  say line
  give back "second"
end
parallel.run([first_child, second_child])
"#;
    let message = both_error_quiet(source);
    assert!(
        message.contains("Output past the limit")
            && message.contains(&redblue::wasm::MAX_OUTPUT_BYTES.to_string()),
        "output merged from parallel children must be charged to one program limit, got: {message}"
    );
}

#[test]
fn edge_nested_parallel_scopes_join_inner_before_outer() {
    let source = r#"
to inner_a()
  give back 4
end
to inner_b()
  give back 6
end
set outer_first to to ()
  set inner to parallel.run([inner_a, inner_b])
  say "inner " + to_text(inner[0]) + "," + to_text(inner[1])
  give back "outer-first"
end
set outer_second to to ()
  give back "outer-second"
end

set results to parallel.run([outer_first, outer_second])
say to_text(results[0])
say to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["inner 4,6", "outer-first", "outer-second"],
        "a nested parallel scope must join its inner children before its parent returns"
    );
}

#[test]
fn edge_declared_channel_and_parallel_modules_take_precedence() {
    let source = r#"
module channel
  to create()
    give back "shadowed channel"
  end
  export all
end

module parallel
  to run()
    give back "shadowed parallel"
  end
  export all
end

say channel.create()
say parallel.run()
"#;
    assert_eq!(
        both_output(source),
        vec!["shadowed channel", "shadowed parallel"],
        "a program-declared module must shadow the built-in primitive"
    );
}
