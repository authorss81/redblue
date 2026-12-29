//! Phase 211 — `async to`, `spawn`, `await` and channel interplay on both
//! engines, plus copy-on-write list append aliasing semantics.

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
    let chunk = redblue::bytecode::compile_program(&program).map_err(|e| e.to_string())?;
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

fn both_runtime_errors(source: &str) -> (redblue::Error, redblue::Error) {
    let program = parse(source).expect("source should parse");
    let (_, walked) = redblue::run_isolated(&program);
    let walked = walked.expect_err("the tree-walking engine must refuse the program");
    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vmmed = vm
        .run(&chunk)
        .expect_err("the bytecode VM must refuse the program");
    assert_eq!(
        walked.to_string(),
        vmmed.to_string(),
        "the two engines must refuse with the same message"
    );
    (walked, vmmed)
}

#[test]
fn async_declaration_and_await_run_on_both_engines() {
    let source = r#"
async to double_async(x)
    give back x * 2
end

set task to spawn double_async(21)
say await task

async to add_async(a, b)
    give back a + b
end
set t2 to add_async(40, 2)
say await t2
"#;
    assert_eq!(both_output(source), vec!["42", "42"]);
}

#[test]
fn edge_await_requires_a_live_task_handle() {
    let source = "say await 5\n";
    let message = both_error(source);
    assert!(
        message.contains("await requires a task handle"),
        "await of a non-handle must name the requirement, got: {message}"
    );
}

#[test]
fn edge_spawn_requires_a_function() {
    let source = "set not_a_function to 5\nset task to spawn not_a_function()\n";
    let message = both_error(source);
    assert!(
        message.contains("spawn requires a function"),
        "spawn of a non-function must name the requirement, got: {message}"
    );
}

#[test]
fn async_task_failure_propagates_to_await() {
    let source = r#"
async to broken()
    give back 1 / 0
end
set task to broken()
say await task
"#;
    let message = both_error(source);
    assert!(
        message.contains("division") || message.contains("zero"),
        "a failing task must propagate its failure to await, got: {message}"
    );
}

#[test]
fn async_tasks_interoperate_with_channels() {
    let source = r#"
set c to new channel(2)

async to produce(channel)
    send "one" to channel
    send "two" to channel
    give back "produced"
end

set producer to spawn produce(c)
say await producer
say receive from c
say receive from c
"#;
    assert_eq!(both_output(source), vec!["produced", "one", "two"]);
}

#[test]
fn async_consumer_receives_messages_sent_before_await() {
    let source = r#"
set c to new channel

async to consume(channel)
    set first to receive from channel
    set second to receive from channel
    say first + "+" + second
    give back 99
end

send "left" to c
send "right" to c
set consumer to spawn consume(c)
say await consumer
"#;
    assert_eq!(both_output(source), vec!["left+right", "99"]);
}

#[test]
fn edge_await_finished_task_is_refused() {
    let source = r#"
to quick()
    give back 7
end
set t to spawn quick()
say await t
say await t
"#;
    let message = both_error(source);
    assert!(
        message.contains("already finished"),
        "awaiting a finished task must name the finished state, got: {message}"
    );
}

#[test]
fn edge_async_words_remain_ordinary_identifiers() {
    let source = r#"
set async to 3
set spawn to 4
set await to 5
set async_task to async + spawn + await
say async_task
"#;
    assert_eq!(both_output(source), vec!["12"]);
}

#[test]
fn copy_on_write_append_grows_a_list_in_a_tight_loop_without_aliasing() {
    let source = r#"
set xs to []
set alias to xs
repeat 200 times
    append("xs", 1)
end
say length(xs)
say length(alias)
"#;
    assert_eq!(both_output(source), vec!["200", "0"]);
}

#[test]
fn edge_async_task_preserves_argument_order_and_arithmetic() {
    let source = r#"
async to subtract_async(a, b)
    give back a - b
end
set task to spawn subtract_async(10, 3)
say await task
"#;
    assert_eq!(both_output(source), vec!["7"]);
}

#[test]
fn edge_channel_capacity_of_one_accepts_a_single_message() {
    let source = r#"
set c to new channel(1)
send "only" to c
say receive from c
"#;
    assert_eq!(both_output(source), vec!["only"]);
}

#[test]
fn edge_await_nothing_is_refused() {
    let message = both_error("say await nothing\n");
    assert!(
        message.contains("await requires a task handle"),
        "awaiting nothing must name the task-handle requirement, got: {message}"
    );
}

#[test]
fn edge_copy_on_write_append_starts_from_existing_items() {
    let source = r#"
set xs to [1, 2]
append("xs", 3)
say length(xs)
"#;
    assert_eq!(both_output(source), vec!["3"]);
}

#[test]
fn edge_spawn_and_await_words_still_index_with_at() {
    let source = r#"
set spawn to [10, 20]
say spawn at 0
set await to [30, 40]
say await at 1
"#;
    assert_eq!(both_output(source), vec!["10", "40"]);
}

#[test]
fn module_qualified_spawn_runs_on_both_engines() {
    let source = r#"
module Worker
    to twice(x)
        give back x * 2
    end
    export twice
end
set task to spawn Worker.twice(21)
say await task
"#;
    assert_eq!(both_output(source), vec!["42"]);
}

#[test]
fn edge_async_function_passed_to_map_returns_task_handles() {
    let source = r#"
async to double_async(x)
    give back x * 2
end
set tasks to map([1, 2], double_async)
set first to tasks at 0
set second to tasks at 1
say await first
say await second
"#;
    assert_eq!(both_output(source), vec!["2", "4"]);
}

#[test]
fn edge_spawn_of_undeclared_name_matches_on_both_engines() {
    let message = both_error("say await spawn missing_fn()\n");
    assert!(
        message.contains("spawn requires a function, but 'missing_fn' is not declared"),
        "spawn of an undeclared name must name the missing binding, got: {message}"
    );
}

#[test]
fn edge_spawn_of_builtin_matches_on_both_engines() {
    let message = both_error("say await spawn length([1])\n");
    assert!(
        message.contains("spawn requires a function, got <builtin length>"),
        "spawn of a builtin must report the builtin value, got: {message}"
    );
}

#[test]
fn edge_spawn_of_non_named_method_call_is_rejected_before_execution() {
    let source = r#"
to get_record()
    give back { value: 1 }
end
set task to spawn get_record().value(1)
"#;
    assert!(
        parse(source).is_err(),
        "spawn must be rejected in the parser when its receiver is not a name"
    );
    let message = both_error(source);
    assert!(
        message.contains("`spawn` must be followed by a function call"),
        "both engines must reject the shape at parse time, got: {message}"
    );
}

#[test]
fn edge_await_resumes_a_task_that_yields_before_returning() {
    let source = r#"
async to yielding_task()
    set resumed to fiber.yield("paused")
    if resumed is nothing then
        give back 42
    end
    give back "unexpected"
end
set task to spawn yielding_task()
say await task
"#;
    assert_eq!(both_output(source), vec!["42"]);
}

#[test]
fn edge_await_bounds_a_task_that_never_stops_yielding() {
    let source = r#"
async to spinner()
    repeat 5000 times
        fiber.yield(1)
    end
    give back 0
end
say await spinner()
"#;
    let (walked, vmmed) = both_runtime_errors(source);
    for (engine, error) in [("walker", walked), ("vm", vmmed)] {
        assert!(
            matches!(
                error,
                redblue::Error::Limit(redblue::LimitKind::Fiber, _, _)
            ),
            "the {engine} engine must report a fiber limit for a forever-yielding task, got: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("await resumed a yielding task more than 1024 times"),
            "the {engine} refusal must name the await resume bound, got: {message}"
        );
    }
}

#[test]
fn edge_async_recursion_reports_the_fiber_limit_on_both_engines() {
    let source = r#"
async to recurse(n)
    if n <= 0 then
        give back 0
    end
    set child to spawn recurse(n - 1)
    give back 1 + await child
end
say await recurse(100)
"#;
    let (walked, vmmed) = both_runtime_errors(source);
    for (engine, error) in [("walker", walked), ("vm", vmmed)] {
        assert!(
            matches!(
                error,
                redblue::Error::Limit(redblue::LimitKind::Fiber, _, _)
            ),
            "the {engine} engine must report a fiber limit for async recursion, got: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("at most 16 live fibers may exist at once"),
            "the {engine} refusal must name the live-fiber cap, got: {message}"
        );
    }
}

#[test]
fn edge_unawaited_spawned_task_does_not_run_or_error_at_exit() {
    let source = r#"
async to never_run()
    say "task ran"
    give back 1
end
set dropped to spawn never_run()
say "main done"
"#;
    assert_eq!(both_output(source), vec!["main done"]);
}

#[test]
fn edge_async_map_holds_sixteen_handles_and_refuses_a_seventeenth() {
    let items = (1..=16)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let sixteen = format!(
        r#"
async to double_async(x)
    give back x * 2
end
set tasks to map([{items}], double_async)
set total to 0
for each task in tasks
    set total to total + await task
end
say length(tasks)
say total
"#
    );
    assert_eq!(both_output(&sixteen), vec!["16", "272"]);

    let seventeen = format!(
        r#"
async to double_async(x)
    give back x * 2
end
set tasks to map([{items}, 17], double_async)
say length(tasks)
"#
    );
    let (walked, vmmed) = both_runtime_errors(&seventeen);
    for (engine, error) in [("walker", walked), ("vm", vmmed)] {
        assert!(
            matches!(
                error,
                redblue::Error::Limit(redblue::LimitKind::Fiber, _, _)
            ),
            "the {engine} engine must report a fiber limit for a 17-item async map, got: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("at most 16 live fibers may exist at once"),
            "the {engine} refusal must name the live-fiber cap, got: {message}"
        );
    }
}

#[test]
fn edge_private_and_public_async_module_declarations_parse_and_format() {
    let source = r#"
module Worker
    private async to hidden()
        give back 42
    end
    public async to open()
        set task to spawn hidden()
        give back await task
    end
    export all
end
say await Worker.open()
"#;
    assert_eq!(both_output(source), vec!["42"]);
    assert!(
        redblue::parser::parse(
            redblue::lexer::Lexer::tokenize("public async to f()\n    give back 1\nend\n")
                .expect("public async declaration should lex")
        )
        .is_ok(),
        "an explicit public async declaration should parse"
    );
    let formatted = redblue::formatter::format(source).expect("async module should format");
    assert!(
        formatted.contains("private async to hidden()"),
        "the formatter must preserve private on async declarations:\n{formatted}"
    );
    assert_eq!(
        redblue::formatter::format(&formatted).expect("formatting a second time"),
        formatted,
        "formatting a private async declaration must be stable"
    );
}

#[test]
fn edge_await_inside_task_spawns_and_awaits_child() {
    let source = r#"
async to child_task(n)
    give back n + 1
end
async to parent_task(n)
    set child to spawn child_task(n)
    set answer to await child
    give back answer * 2
end
set root to spawn parent_task(20)
say await root
"#;
    assert_eq!(both_output(source), vec!["42"]);
}

#[test]
fn edge_spawn_and_await_words_remain_callable_functions() {
    let source = r#"
to spawn(x)
    give back x + 1
end
to await(x)
    give back x + 2
end
say spawn(10)
say await(20)
"#;
    assert_eq!(both_output(source), vec!["11", "22"]);
}

#[test]
fn module_qualified_async_function_call_returns_task_handle() {
    let source = r#"
module Worker
    async to twice(x)
        give back x * 2
    end
    export twice
end
set task to Worker.twice(21)
say await task
"#;
    assert_eq!(both_output(source), vec!["42"]);
}

#[test]
fn edge_async_function_with_lru_cache_memoises_on_both_engines() {
    let source = r#"
set calls to 0
lru_cache(10) async to cached_async(n)
    set calls to calls + 1
    give back n * 2
end
set first to spawn cached_async(21)
say await first
set second to spawn cached_async(21)
say await second
say calls
"#;
    assert_eq!(both_output(source), vec!["42", "42", "1"]);
}

#[test]
fn edge_async_function_contracts_are_rejected_by_both_engines() {
    let source = r#"
async to positive(x)
    needs x > 0
    give back x
end
say await positive(1)
"#;
    let message = both_error(source);
    assert!(
        message.contains("contracts are not supported on `async to` declarations yet"),
        "async contracts must be refused with the documented message, got: {message}"
    );
    let program = parse(source).expect("the parser still accepts contract clauses");
    let analyzed = redblue::analyzer::analyze(&program)
        .expect_err("the analyzer must reject contracts on async declarations");
    assert!(
        analyzed
            .message()
            .contains("contracts are not supported on `async to` declarations yet"),
        "the analyzer refusal must match, got: {analyzed}"
    );
    assert!(
        !analyzed.message().contains("Unknown variable"),
        "rejecting an async contract must still declare its name, got: {analyzed}"
    );
}

#[test]
fn edge_channel_zero_capacity_is_refused() {
    let source = "set c to new channel(0)\n";
    let program = parse(source).expect("the channel declaration should parse");
    let (_, walked) = redblue::run_isolated(&program);
    assert!(
        walked.is_err(),
        "the tree-walking engine must refuse a zero-capacity channel"
    );
    let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let vmmed = vm.run(&chunk);
    assert!(
        vmmed.is_err(),
        "the bytecode VM must refuse a zero-capacity channel"
    );
    let message = vmmed
        .expect_err("the zero-capacity channel must fail")
        .to_string();
    assert!(
        message.contains("whole capacity from 1"),
        "a zero-capacity channel must be refused with the documented capacity error, got: {message}"
    );
}

#[test]
fn edge_channel_capacity_above_maximum_is_refused() {
    let message = both_error("set c to new channel(1048577)\n");
    assert!(
        message.contains("whole capacity from 1"),
        "a channel above the maximum capacity must be refused with the documented capacity error, got: {message}"
    );
}

#[test]
fn edge_async_task_carries_nested_record_through_channel() {
    let source = r#"
async to produce(channel)
    send { name: "worker", scores: [1, 2, 3] } to channel
    give back 1
end
set c to new channel(1)
set task to spawn produce(c)
say await task
set payload to receive from c
say payload.name
say length(payload.scores)
"#;
    assert_eq!(both_output(source), vec!["1", "worker", "3"]);
}
