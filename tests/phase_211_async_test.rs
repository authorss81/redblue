//! Phase 211 — `async to`, `spawn`, `await` and channel interplay on both
//! engines, plus in-place list growth in tight loops.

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
fn in_place_append_grows_a_list_in_a_tight_loop_without_aliasing() {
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
fn edge_in_place_append_starts_from_existing_items() {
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
