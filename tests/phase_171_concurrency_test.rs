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

type EngineRun = (Result<Vec<String>, String>, Vec<String>);

fn both_with_limits_and_output(
    source: &str,
    max_iterations: usize,
    max_steps: usize,
) -> (EngineRun, EngineRun) {
    let program = parse(source).expect("source should parse");

    let mut walker = redblue::Vm::with_limits(max_iterations, max_steps);
    let walker_outcome = walker
        .run_quietly(&program)
        .map_err(|error| error.to_string());
    let walked_output = walker.take_output();
    let walked = walker_outcome.map(|_| walked_output.clone());

    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::with_limits(max_iterations, max_steps);
    vm.set_echo(false);
    let vm_outcome = vm.run(&chunk).map_err(|error| error.to_string());
    let vm_output = vm.take_output();
    let vmmed = vm_outcome.map(|_| vm_output.clone());
    ((walked, walked_output), (vmmed, vm_output))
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
fn edge_channel_receive_wakes_when_parallel_sender_sends() {
    let source = r#"
set c to channel.create()
to consumer()
  say "received " + channel.receive(c)
  give back "consumer"
end
to producer()
  channel.send(c, "hello")
  give back "producer"
end
set results to parallel.run([consumer, producer])
say to_text(results[0]) + "," + to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["received hello", "consumer,producer"],
        "receiving from an empty open channel must wake when a parallel sibling sends"
    );
}

#[test]
fn edge_channel_close_wakes_blocked_parallel_receiver_with_closed_error() {
    let source = r#"
set c to channel.create()
to waiter()
  give back channel.receive(c)
end
to closer()
  channel.close(c)
end
parallel.run([waiter, closer])
"#;
    assert!(
        walker_output(source).is_err(),
        "the tree-walking engine must report a closed-channel receive as an error"
    );
    assert!(
        vm_output(source).is_err(),
        "the bytecode engine must report a closed-channel receive as an error"
    );
    let message = both_error(source);
    assert!(
        message.to_lowercase().contains("closed"),
        "closing a channel must wake a blocked parallel receiver with a closed error, got: {message}"
    );
}

#[test]
fn edge_channel_bounded_sender_wakes_on_close_with_closed_error() {
    let source = r#"
set c to channel.create(1)
channel.send(c, "filled")
to blocked_sender()
  channel.send(c, "overflow")
  give back "unexpected"
end
to closer()
  channel.close(c)
end
parallel.run([blocked_sender, closer])
"#;
    let message = both_error(source);
    assert!(
        message.to_lowercase().contains("closed"),
        "closing a full bounded channel must wake a blocked parallel sender with a closed error, got: {message}"
    );
}

#[test]
fn edge_parallel_sibling_error_wakes_blocked_channel_waiters() {
    let receiver_first = r#"
set c to channel.create()
to receiver()
  give back channel.receive(c)
end
to failing()
  give back 1 / 0
end
parallel.run([receiver, failing])
"#;
    let message = both_error(receiver_first);
    assert!(
        message.contains("Division by zero"),
        "a sibling error must wake and supersede a blocked receiver, got: {message}"
    );

    let blocked_sender = r#"
set c to channel.create(1)
channel.send(c, "filled")
to sender()
  channel.send(c, "overflow")
  give back "unexpected"
end
to failing()
  give back 1 / 0
end
parallel.run([sender, failing])
"#;
    let message = both_error(blocked_sender);
    assert!(
        message.contains("Division by zero"),
        "a sibling error must wake and supersede a full-channel sender, got: {message}"
    );
}

#[test]
fn edge_inline_sibling_failure_wakes_blocked_channel_receiver() {
    let source = r#"
set c to channel.create()
parallel.run([to() channel.receive(c) end, to() give back 1 / 0 end])
"#;
    let message = both_error(source);
    assert!(
        message.contains("Division by zero"),
        "an inline failing sibling must wake a blocked receiver with the sibling error, got: {message}"
    );
}

#[test]
fn edge_unbounded_channel_buffer_cap_is_a_catchable_limit_in_both_engines() {
    let source = r#"
set c to channel.create()
set sent to 0
try
  repeat 20000 times
    channel.send(c, sent)
    set sent to sent + 1
  end
  say "unexpected"
catch error of Limit
  say "limit " + error.kind
end
"#;
    assert_eq!(both_output(source), vec!["limit Limit"]);
}

#[test]
fn edge_channel_wait_wakes_when_sibling_returns_without_sending() {
    let receiver = r#"
set c to channel.create()
to waiter()
  give back channel.receive(c)
end
to idle()
  give back 1
end
parallel.run([waiter, idle])
"#;
    let message = both_error(receiver);
    assert!(
        message.contains("no other task is runnable"),
        "a receiver must not wait forever after its last sibling returned, got: {message}"
    );

    let sender = r#"
set c to channel.create(1)
channel.send(c, "filled")
to blocked_sender()
  channel.send(c, "overflow")
  give back "unexpected"
end
to idle()
  give back 1
end
parallel.run([blocked_sender, idle])
"#;
    let message = both_error(sender);
    assert!(
        message.contains("no other task is runnable"),
        "a sender must not wait forever after its last sibling returned, got: {message}"
    );
}

#[test]
fn edge_nested_wait_wakes_when_outer_sibling_returns_without_sending() {
    let source = r#"
set c to channel.create()
to nested_waiter()
  give back parallel.run([to () give back channel.receive(c) end])
end
to idle()
  time.sleep(0.05)
  give back 1
end
parallel.run([nested_waiter, idle])
"#;
    let message = both_error(source);
    assert!(
        message.contains("no other task is runnable"),
        "a waiter parked in a nested scope must wake when its outer sibling returns without progress, got: {message}"
    );
}

#[test]
fn edge_nested_scope_cancellation_preserves_outer_sibling_error_precedence() {
    let source = r#"
set c to channel.create()
to nested_waiter()
  give back parallel.run([to () give back channel.receive(c) end])
end
to failing()
  time.sleep(0.05)
  give back 1 / 0
end
parallel.run([nested_waiter, failing])
"#;
    let message = both_error(source);
    assert!(
        message.contains("Division by zero"),
        "an outer sibling's real error must win over a nested scope's induced cancellation, got: {message}"
    );
    assert!(
        !message.contains("cancelled because another task failed"),
        "the nested cancellation error must not mask the outer sibling's failure, got: {message}"
    );
}

#[test]
fn edge_main_thread_channel_wait_refuses_when_no_other_task_is_runnable() {
    let message = both_error("channel.receive(channel.create())\n");
    assert!(
        message.contains("no other task is runnable"),
        "a lone main thread must refuse to block on an empty channel, got: {message}"
    );

    let message = both_error(
        "set c to channel.create(1)\nchannel.send(c, \"filled\")\nchannel.send(c, \"overflow\")\n",
    );
    assert!(
        message.contains("no other task is runnable"),
        "a lone main thread must refuse to block on a full bounded channel, got: {message}"
    );
}

#[test]
fn edge_parallel_child_looping_past_shared_budget_with_trivial_sibling() {
    let source = r#"
set spinner to to ()
  say "spinner started"
  set n to 0
  repeat 100000 times
    set n to n + 1
  end
  say "spinner done"
  give back n
end
set trivial to to ()
  give back 1
end
parallel.run([spinner, trivial])
"#;
    let ((walked, walked_output), (vmmed, vmmed_output)) =
        both_with_limits_and_output(source, 100_000, 50);
    let walked_error = walked.expect_err("the spinner must exhaust the shared step budget");
    let vmmed_error = vmmed.expect_err("the bytecode spinner must exhaust the shared budget");
    assert_eq!(
        walked_error, vmmed_error,
        "both engines must report the same shared budget refusal"
    );
    assert!(
        walked_error.contains("Step budget of 50"),
        "the refusal must name the shared budget, got: {walked_error}"
    );
    assert_eq!(
        walked_output, vmmed_output,
        "both engines must merge the same output on the shared-budget error path"
    );
    assert!(
        walked_output.contains(&"spinner started".to_string()),
        "the looping child must have started before exhausting the shared budget"
    );
    assert!(
        !walked_output.contains(&"spinner done".to_string()),
        "the shared budget must stop the looping child before it finishes"
    );
}

#[test]
fn edge_runtime_child_error_beats_sibling_output_limit() {
    let source = r#"
set line to text.pad("x", 1000000, "x")
say line
say line
say line
to failing()
  give back 1 / 0
end
to noisy()
  say line
  say line
  give back "noisy"
end
parallel.run([failing, noisy])
"#;
    let message = both_error_quiet(source);
    assert!(
        message.contains("Division by zero"),
        "a failing child's Runtime error must not be masked by a sibling's output overflow, got: {message}"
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

#[test]
fn edge_fiber_parallel_child_blocked_on_empty_channel_fails_cleanly() {
    let source = r#"
set c to channel.create()
set worker to to ()
  give back parallel.run([to () give back channel.receive(c) end])
end
set f to fiber.spawn(worker)
fiber.resume(f)
"#;
    let message = both_error(source);
    assert!(
        message.contains("no other task is runnable"),
        "a fiber whose only parallel child blocks on an empty channel must fail cleanly, got: {message}"
    );
}

#[test]
fn edge_fiber_inside_parallel_child_receives_from_sibling() {
    let source = r#"
set c to channel.create()
to receiver()
  set f to fiber.spawn(to ()
    give back channel.receive(c)
  end)
  give back fiber.resume(f)
end
to producer()
  time.sleep(0.05)
  channel.send(c, "from sibling")
  give back "sent"
end
set results to parallel.run([receiver, producer])
say to_text(results[0])
say to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["from sibling", "sent"],
        "a fiber inside a parallel child must be able to park until a sibling sends"
    );
}

#[test]
fn edge_channel_handle_display_is_opaque_and_deterministic() {
    let source = r#"
set c to channel.create()
say c
say to_text(c)
"#;
    let first = both_output(source);
    let second = both_output(source);
    assert_eq!(
        first,
        vec!["{}", "{}"],
        "printing a channel handle must hide its internal marker field"
    );
    assert_eq!(
        first, second,
        "two programs run in the same process must print a channel handle identically"
    );
    assert!(
        first.iter().all(|line| !line.contains("__channel_handle")),
        "the channel handle's internal marker must not reach program output: {first:?}"
    );
}

#[test]
fn edge_nested_scope_send_wakes_outer_waiter_deterministically() {
    let source = r#"
set ch to channel.create()
to waiter()
  give back channel.receive(ch)
end
to nested_sender()
  set inner to parallel.run([to () give back 1 end])
  channel.send(ch, inner[0] + 41)
  give back "sent"
end
set results to parallel.run([waiter, nested_sender])
say to_text(results[0])
say to_text(results[1])
"#;
    assert_eq!(
        both_output(source),
        vec!["42", "sent"],
        "an outer waiter must wake when a nested-scope sibling sends, never fail with a false deadlock"
    );

    let failing = r#"
set ch to channel.create()
to waiter()
  give back channel.receive(ch)
end
to nested_failure()
  set inner to parallel.run([to () give back 1 / 0 end])
  channel.send(ch, inner[0])
  give back "unreachable"
end
parallel.run([waiter, nested_failure])
"#;
    let message = both_error(failing);
    assert!(
        message.contains("Division by zero"),
        "a nested child's real failure must win over a false outer deadlock, got: {message}"
    );
}

#[test]
fn edge_forked_scratch_vm_parallel_child_blocked_fails_cleanly() {
    let program = parse(
        r#"
set c to channel.create()
parallel.run([to () give back channel.receive(c) end])
"#,
    )
    .expect("source should parse");
    let root = redblue::Vm::new();
    let mut scratch = root.fork();
    let error = scratch
        .run_quietly(&program)
        .expect_err("a scratch fork's blocked child must not hang")
        .to_string();
    assert!(
        error.contains("no other task is runnable"),
        "a forked scratch VM must release its inherited slot while its parallel child blocks, got: {error}"
    );
}
