//! Escape analysis and scalar replacement of temporary records.
//!
//! A record bound to a name whose only uses are field reads and existing-field
//! writes inside one block never escapes. The bytecode VM keeps its fields as
//! scalar slots instead of allocating a `Fields` map and a record handle on
//! every turn of the loop. Any use that could observe the record as a value —
//! returning it, storing it in a list, aliasing it, or capturing it in a
//! closure, even one written in a conditional branch — must fall back to a real
//! heap record with unchanged semantics.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{compile_program, Block, BlockKind, Chunk, Constant, Instruction, Opcode};
use redblue::compile_source;
use redblue::lexer::Lexer;
use redblue::Error;

struct CountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING.with(|counting| {
            if counting.get() {
                COUNT.with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Compiles a fixture that deliberately refers to bindings left in the VM by
/// an earlier run, bypassing the single-program analyzer just as the existing
/// cross-run materialization test builds its reader chunk directly.
fn compile_unchecked(source: &str) -> Chunk {
    let tokens = Lexer::tokenize(source)
        .unwrap_or_else(|error| panic!("unchecked fixture must lex: {error}\n{source}"));
    let program = redblue::parser::parse(tokens)
        .unwrap_or_else(|error| panic!("unchecked fixture must parse: {error}\n{source}"));
    compile_program(&program)
        .unwrap_or_else(|error| panic!("unchecked fixture must compile: {error}\n{source}"))
}

/// Runs `source` on the bytecode VM and returns the VM, printed lines, final
/// value as text, and the allocations made while the program ran.
fn run_counted_vm(source: &str) -> (BytecodeVm, Vec<String>, String, usize) {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {error}\n{source}"));
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    COUNT.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let result = vm.run(&chunk);
    COUNTING.with(|counting| counting.set(false));
    let allocations = COUNT.with(|count| count.get());
    let output = vm.take_output();
    let value = result
        .unwrap_or_else(|error| panic!("source must run: {error}\n{source}"))
        .to_string();
    (vm, output, value, allocations)
}

/// Runs `source` on the bytecode VM and returns its printed lines, final value
/// as text, and the allocations made while the program ran.
fn run_counted(source: &str) -> (Vec<String>, String, usize) {
    let (_vm, output, value, allocations) = run_counted_vm(source);
    (output, value, allocations)
}

/// Like [`run_counted`], also returning the VM's inline-cache counters.
fn run_counted_with_cache(source: &str) -> (Vec<String>, String, usize, usize, usize) {
    let (vm, output, value, allocations) = run_counted_vm(source);
    (
        output,
        value,
        allocations,
        vm.inline_cache_hits(),
        vm.inline_cache_misses(),
    )
}

#[test]
fn sra_eliminates_temporary_record_allocations() {
    let turns = 200;
    let plain = format!(
        "set one to 1\n\
         set total to 0\n\
         repeat {turns} times\n\
             set total to one\n\
         end\n\
         say total\n"
    );
    let temporary = format!(
        "set one to 1\n\
         set total to 0\n\
         repeat {turns} times\n\
             set p to {{x: one}}\n\
             set total to p.x\n\
         end\n\
         say total\n"
    );

    let heap = format!(
        "set one to 1\n\
         set total to 0\n\
         repeat {turns} times\n\
             set p to {{x: one}}\n\
             set total to p.x\n\
         end\n\
         say total\n\
         say p\n"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (record_output, record_value, record_allocations) = run_counted(&temporary);

    assert_eq!(
        record_output, plain_output,
        "both loops must print the same"
    );
    assert_eq!(record_value, plain_value, "both loops must end the same");
    assert!(
        record_allocations + turns / 2 < heap_allocations,
        "a non-escaping temporary record must not allocate per loop turn: \
         record loop allocated {record_allocations} times, heap loop \
         {heap_allocations} times over {turns} turns"
    );
}

#[test]
fn sra_preserves_field_writes_and_duplicate_keys() {
    let source = "\
set one to 1
set total to 0
repeat 5 times
    set p to {x: one, x: one + 1}
    set p.x to p.x + 10
    set total to p.x
end
say total
say p.x
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["12", "12"],
        "the last duplicate key must win and a field write must update that slot"
    );
}

#[test]
fn sra_eliminates_field_write_loop_allocations() {
    let turns = 200;
    let plain = format!(
        "set total to 0\n\
         repeat {turns} times\n\
             set total to 2\n\
         end\n\
         say total\n"
    );
    let record = format!(
        "set one to 1\n\
         set total to 0\n\
         repeat {turns} times\n\
             set p to {{x: one}}\n\
             set p.x to p.x + 1\n\
             set total to p.x\n\
         end\n\
         say total\n"
    );
    let heap = format!(
        "set one to 1\n\
         set total to 0\n\
         repeat {turns} times\n\
             set p to {{x: one}}\n\
             set p.x to p.x + 1\n\
             set total to p.x\n\
         end\n\
         say total\n\
         say p\n"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (record_output, record_value, record_allocations) = run_counted(&record);

    assert_eq!(
        record_output, plain_output,
        "both loops must print the same"
    );
    assert_eq!(record_value, plain_value, "both loops must end the same");
    assert!(
        record_allocations + turns / 2 < heap_allocations,
        "a record loop that writes a field must still scalar-replace the \
         literal and intercept the write sites: record loop allocated \
         {record_allocations} times, heap loop {heap_allocations} times over \
         {turns} turns"
    );
}

#[test]
fn sra_materializes_the_final_record_into_the_global_binding() {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let first = compile_source(
        "\
set p to {x: 7}
repeat 3 times
    set p.x to p.x + 1
end
say p.x
",
    )
    .expect("the scalar-replaced program must compile");
    vm.run(&first)
        .expect("the scalar-replaced program must run");
    assert_eq!(vm.take_output(), vec!["10"]);

    // Built directly rather than compiled, because the analyzer checks one
    // program at a time and would reject `p` as unknown in a second source.
    let second = Chunk {
        constants: vec![
            Constant::Text("p".to_string()),
            Constant::Text("x".to_string()),
        ],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                Instruction {
                    opcode: Opcode::Load,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::LoadProperty,
                    arg: 1,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Say,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
            ],
            blocks: Vec::new(),
        },
    };
    vm.run(&second)
        .expect("the materialized record must remain readable through the VM's globals");
    assert_eq!(
        vm.take_output(),
        vec!["10"],
        "the record must be materialized into its global binding when the frame ends"
    );
}

#[test]
fn returned_record_escapes_and_keeps_record_semantics() {
    let source = "\
to make_point(x)
    set p to {x: x, y: x + 1}
    give back p
end
set point to make_point(4)
say point.x
say point.y
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["4", "5"],
        "a returned temporary record must stay a real record with both fields"
    );
}

#[test]
fn listed_record_escapes_and_keeps_record_semantics() {
    let source = "\
set first to []
for each i in [1, 2, 3]
    set p to {x: i}
    set first to [p]
end
say first[0].x
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["3"],
        "a record stored in a list must keep its fields and not be scalar-replaced"
    );
}

#[test]
fn edge_closure_escape_inside_conditional_branch_disables_sra_safely() {
    let turns = 200;
    let plain = format!(
        "set one to 1\n\
         set flag to no\n\
         set total to 0\n\
         repeat {turns} times\n\
             if flag then\n\
                 set held to 0\n\
             end\n\
             set total to one\n\
         end\n\
         say total\n"
    );
    let escaped = format!(
        "set one to 1\n\
         set flag to no\n\
         set total to 0\n\
         repeat {turns} times\n\
             set p to {{x: one}}\n\
             if flag then\n\
                 set held to to () give back p.x end\n\
             end\n\
             set total to p.x\n\
         end\n\
         say total\n"
    );
    let (plain_output, plain_value, plain_allocations) = run_counted(&plain);
    let (escaped_output, escaped_value, escaped_allocations) = run_counted(&escaped);
    assert_eq!(escaped_output, plain_output);
    assert_eq!(escaped_value, plain_value);
    assert!(
        escaped_allocations > plain_allocations + 64,
        "a closure mentioning the record in a conditional branch must disable \
         scalar replacement even when the branch is not taken: escaped loop \
         allocated {escaped_allocations} times, plain loop {plain_allocations} \
         times over {turns} turns"
    );
}

#[test]
fn sra_field_arithmetic_failure_is_a_clean_runtime_error() {
    let chunk = compile_source(
        "\
set p to {x: 1}
set bad to p.x + \"oops\"
",
    )
    .expect("the failing program must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let error = vm
        .run(&chunk)
        .expect_err("adding a text value to a scalar-replaced record field must fail cleanly");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "the failure kind must stay Runtime: {error:?}"
    );
    assert_eq!(error.message(), "Cannot add non-numbers");
}

#[test]
fn sra_preserves_unicode_field_values() {
    let source = "\
repeat 2 times
    set p to {x: \"café 世界 🎉\"}
    set text to p.x
end
say text
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["café 世界 🎉"],
        "scalar slots must carry text values without loss or mangling"
    );
}

#[test]
fn sra_preserves_nested_record_field_values() {
    let source = "\
repeat 2 times
    set outer to {inner: {x: 7}, y: 2}
    set total to outer.inner.x + outer.y
end
say total
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["9"],
        "a nested record value must stay readable through a scalar-replaced outer record"
    );
}

#[test]
fn sra_empty_record_loop_eliminates_allocations() {
    let turns = 200;
    let plain = format!(
        "repeat {turns} times\n\
             set total to 1\n\
         end\n"
    );
    let empty = format!(
        "repeat {turns} times\n\
             set p to {{}}\n\
         end\n"
    );

    let heap = format!(
        "repeat {turns} times\n\
             set p to {{}}\n\
         end\n\
         say p\n"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (empty_output, empty_value, empty_allocations) = run_counted(&empty);

    assert_eq!(empty_output, plain_output);
    assert_eq!(empty_value, plain_value);
    assert!(
        empty_allocations + turns / 2 < heap_allocations,
        "an empty non-escaping record temporary must not allocate per turn: \
         empty loop allocated {empty_allocations} times, heap loop \
         {heap_allocations} times over {turns} turns"
    );
}

#[test]
fn missing_or_added_fields_fall_back_to_a_heap_record() {
    let source = "\
set p to {x: 1}
say p.missing is nothing
set p.y to 2
say p.y
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["yes", "2"],
        "reading an absent field or adding a field must keep normal record semantics"
    );
}

#[test]
fn edge_sra_inline_cache_accounting_matches_record_reads() {
    let turns = 200;
    let plain = format!(
        "set total to 0
repeat {turns} times
    set total to total + 1
end
say total
"
    );
    let record = format!(
        "set total to 0
repeat {turns} times
    set p to {{x: 1, y: 2}}
    set total to total + p.x
end
say total
"
    );
    // The same loop with the record escaping after it forces the heap path.
    // Comparing allocations against it pins that scalar replacement (not the
    // ordinary heap record cache) ran the loop below.
    let heap = format!(
        "set total to 0
repeat {turns} times
    set p to {{x: 1, y: 2}}
    set total to total + p.x
end
say total
say p
"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations, heap_hits, heap_misses) = run_counted_with_cache(&heap);
    assert!(
        heap_hits >= turns - 1 && heap_misses >= 1,
        "the heap baseline must exercise the inline cache: hits={heap_hits} \
         misses={heap_misses}"
    );
    let (output, value, allocations, hits, misses) = run_counted_with_cache(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(output, vec![turns.to_string()]);
    assert!(
        allocations + turns < heap_allocations,
        "the inline-cache test must run a scalar-replaced record, not a heap \
         record: allocated {allocations} times, heap loop {heap_allocations} \
         times over {turns} turns"
    );
    assert_eq!(
        hits, 0,
        "scalar-replaced reads come from scalar slots and must not touch the \
         inline-cache hit counter: hits={hits} misses={misses}"
    );
    assert_eq!(
        misses, 0,
        "scalar-replaced reads must not fabricate inline-cache misses: \
         hits={hits} misses={misses}"
    );
}

#[test]
fn edge_sra_empty_singleton_and_boundary_fields_keep_values() {
    let source = "\
set empty to {}
set one to {only: 5}
set p to {first: 1, middle: 2, last: 3}
set total to 0
repeat 10 times
    set total to total + one.only + p.first + p.last
end
say total
say empty is nothing
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["90", "no"],
        "empty, singleton, and boundary fields must stay correct under scalar replacement"
    );
}

#[test]
fn edge_sra_property_on_nested_scalar_number_fails_cleanly() {
    let chunk = compile_source(
        "\
set p to {x: 1}
say p.x.y
",
    )
    .expect("the invalid property chain must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let error = vm
        .run(&chunk)
        .expect_err("reading a property of a scalar field value must fail");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "the failure kind must stay Runtime: {error:?}"
    );
    assert_eq!(error.message(), "Cannot access property on non-object");
}

#[test]
fn edge_sra_duplicate_keys_and_reinitialization_keep_last_wins() {
    let source = "\
set total to 0
repeat 10 times
    set p to {x: 1, x: 2}
    set total to total + p.x
    set p to {x: 3, x: 4}
    set total to total + p.x
end
say total
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["60"],
        "reinitializing a scalar-replaced record must keep the last duplicate key value"
    );
}

#[test]
fn edge_sra_repeated_function_calls_share_inline_cache_sites() {
    let turns = 200;
    let calls = 3;
    let plain = format!(
        "to sum_values(v)
    set total to 0
    repeat {turns} times
        set total to total + v
    end
    give back total
end
set acc to 0
repeat {calls} times
    set acc to acc + sum_values(1)
end
say acc
"
    );
    let record = format!(
        "to sum_values(v)
    set total to 0
    repeat {turns} times
        set p to {{x: v}}
        set total to total + p.x
    end
    give back total
end
set acc to 0
repeat {calls} times
    set acc to acc + sum_values(1)
end
say acc
"
    );
    let heap = format!(
        "to sum_values(v)
    set total to 0
    repeat {turns} times
        set p to {{x: v}}
        set total to total + p.x
    end
    say p
    give back total
end
set acc to 0
repeat {calls} times
    set acc to acc + sum_values(1)
end
say acc
"
    );
    let reads = turns * calls;
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (output, value, allocations, hits, misses) = run_counted_with_cache(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(output, vec![format!("{}", reads)]);
    assert!(
        allocations + reads / 2 < heap_allocations,
        "the called function's loop must be scalar-replaced: allocated \
         {allocations} times, heap loop {heap_allocations} times"
    );
    assert_eq!(
        misses, 0,
        "repeated calls to a scalar-replaced site must not fabricate inline-cache \
         misses: hits={hits} misses={misses}"
    );
    assert_eq!(
        hits, 0,
        "repeated scalar-replaced reads come from scalar slots and must not touch \
         the inline-cache hit counter: hits={hits} misses={misses}"
    );
}

#[test]
fn edge_sra_mixed_inactive_active_reads_only_count_heap_accesses() {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let setup = compile_source("set p to {x: 10}\n").expect("the setup must compile");
    vm.run(&setup).expect("the setup must run");

    // The same property site is read once before the conditional literal runs
    // (on the heap binding) and once after it activates scalar replacement.
    // Only the heap read may move the inline-cache counters.
    let later = compile_unchecked(
        "\
set flag to yes
set before to p.x
if flag then
    set p to {x: 20}
end
set after to p.x
say before
say after
",
    );
    vm.run(&later)
        .expect("mixed inactive and active reads must run");
    assert_eq!(
        vm.take_output(),
        vec!["10", "20"],
        "the read before activation must see the old binding and the read after \
         must see the scalar-replaced literal"
    );
    assert_eq!(
        vm.inline_cache_misses(),
        1,
        "only the inactive heap read may count as a miss: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
    assert_eq!(
        vm.inline_cache_hits(),
        0,
        "the active scalar-replaced read must not count as an inline-cache hit: \
         hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_sra_loop_variable_binding_is_not_promoted_to_global() {
    let source = "\
set out to 0
for each r from 1 to 3
    set r to {x: 5}
    set out to r.x
end
say out
";
    let chunk = compile_source(source).expect("the loop program must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).expect("the loop program must run");
    assert_eq!(vm.take_output(), vec!["5"]);

    let reader = compile_unchecked("say r\n");
    let error = vm
        .run(&reader)
        .expect_err("the per-turn loop variable must not leak into globals after the frame");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "the leaked-name failure must stay Runtime: {error:?}"
    );
    assert_eq!(error.message(), "Unknown variable 'r'");
}

#[test]
fn edge_sra_loop_variable_shadowing_preserves_global_binding() {
    let source = "\
set out to 0
set r to {x: 1}
for each r from 1 to 3
    set r to {x: 5}
    set out to r.x
end
say out
say r.x
";
    let chunk = compile_source(source).expect("the shadowing program must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).expect("the shadowing program must run");
    assert_eq!(
        vm.take_output(),
        vec!["5", "1"],
        "the loop's per-turn binding must shadow without overwriting the outer record"
    );
}

#[test]
fn edge_sra_active_in_function_frame_failure() {
    let source = "\
to fail_after_record()
    set p to {x: 4}
    set p.x to p.x + 1
    set bad to p.x + \"oops\"
end
try
    fail_after_record()
catch error
    say \"caught\"
end
say p.x
";
    let (output, _, _) = run_counted(source);
    assert_eq!(
        output,
        vec!["caught", "5"],
        "an active scalar-replaced function binding must materialize when the frame fails"
    );
}

#[test]
fn edge_sra_active_plan_in_test_frame_materializes() {
    let turns = 200;
    let plain = format!(
        "test \"plain\"
    set total to 0
    repeat {turns} times
        set total to total + 1
    end
    expect total to be {turns}
end
"
    );
    let record = format!(
        "test \"record\"
    set total to 0
    repeat {turns} times
        set p to {{x: 1}}
        set total to total + p.x
    end
    expect total to be {turns}
end
"
    );
    let heap = format!(
        "test \"record heap\"
    set total to 0
    repeat {turns} times
        set p to {{x: 1}}
        set total to total + p.x
    end
    say p
    expect total to be {turns}
end
"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (mut vm, output, value, allocations) = run_counted_vm(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert!(
        allocations + turns / 2 < heap_allocations,
        "the test frame's loop must be scalar-replaced: allocated {allocations} \
         times, heap loop {heap_allocations} times"
    );
    let reader = compile_unchecked("say p.x\n");
    vm.run(&reader)
        .expect("the record materialized by the test frame must be readable");
    assert_eq!(vm.take_output(), vec!["1".to_string()]);
}

#[test]
fn edge_sra_inactive_write_before_literal_falls_back() {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let setup = compile_source("set p to {x: 10}\n").expect("the setup must compile");
    vm.run(&setup).expect("the setup must run");

    // A runtime condition keeps the literal's branch in the bytecode, so the
    // block has a real plan whose candidate is never activated. Reads and
    // writes before that branch must use the existing heap binding.
    let later = compile_unchecked(
        "set flag to no
set before to p.x
set p.x to 20
if flag then
    set p to {x: 99}
end
set after to p.x
say before
say after
",
    );
    vm.run(&later)
        .expect("inactive scalar-replacement actions must fall back to the heap record");
    assert_eq!(
        vm.take_output(),
        vec!["10", "20"],
        "reads and writes before the literal activates must use the existing binding"
    );

    let reader = compile_unchecked("say p.x\n");
    vm.run(&reader)
        .expect("the untouched heap record must remain readable");
    assert_eq!(vm.take_output(), vec!["20"]);
}

#[test]
fn edge_sra_multiple_assignment_tail_falls_back() {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let setup = compile_source(
        "\
constant locked to 0
set p to {x: 9}
set q to {x: 8}
",
    )
    .expect("the setup must compile");
    vm.run(&setup).expect("the setup must run");

    let attempts = compile_unchecked(
        "to attempt_tail()
    set locked, p to 5, {x: 1}
end
to attempt_head()
    set q, locked to {x: 1}, 5
end
try
    attempt_tail()
catch error
    say \"tail caught\"
end
try
    attempt_head()
catch error
    say \"head caught\"
end
",
    );
    vm.run(&attempts)
        .expect("both failed multiple assignments must be caught");
    assert_eq!(
        vm.take_output(),
        vec!["tail caught", "head caught"],
        "each failed multiple assignment must raise its constant refusal"
    );

    let reader = compile_unchecked("say p.x\nsay q.x\n");
    vm.run(&reader)
        .expect("the rolled-back bindings must still be readable");
    assert_eq!(
        vm.take_output(),
        vec!["9", "8"],
        "a failed multiple assignment must leave every target untouched under SRA"
    );
}

#[test]
fn edge_sra_empty_record_materializes() {
    let turns = 200;
    let plain = format!(
        "repeat {turns} times
    set total to 1
end
"
    );
    let empty = format!(
        "repeat {turns} times
    set p to {{}}
end
"
    );
    let (_, _, plain_allocations) = run_counted(&plain);

    let chunk = compile_source(&empty).expect("the empty-record loop must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    COUNT.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let result = vm.run(&chunk);
    COUNTING.with(|counting| counting.set(false));
    let allocations = COUNT.with(|count| count.get());
    result.expect("the empty-record loop must run");
    assert!(
        allocations <= plain_allocations + 64,
        "the empty record loop must be scalar-replaced: allocated {allocations} \
         times, plain loop {plain_allocations} times"
    );

    let reader = compile_unchecked("say p\n");
    vm.run(&reader)
        .expect("the materialized empty record must be readable");
    assert_eq!(
        vm.take_output(),
        vec!["{}".to_string()],
        "an active empty scalar-replaced record must materialize as an empty record"
    );
}

#[test]
fn edge_sra_active_plan_in_method_frame_materializes() {
    let turns = 200;
    let plain = format!(
        "object Counter
    to can total()
        set acc to 0
        repeat {turns} times
            set acc to acc + 1
        end
        give back acc
    end
end
say Counter.total()
"
    );
    let record = format!(
        "object Counter
    to can total()
        set acc to 0
        repeat {turns} times
            set p to {{x: 1}}
            set acc to acc + p.x
        end
        give back acc
    end
end
say Counter.total()
"
    );
    let heap = format!(
        "object Counter
    to can total()
        set acc to 0
        repeat {turns} times
            set p to {{x: 1}}
            set acc to acc + p.x
        end
        say p
        give back acc
    end
end
say Counter.total()
"
    );
    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (mut vm, output, value, allocations) = run_counted_vm(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(output, vec![turns.to_string()]);
    assert!(
        allocations + turns / 2 < heap_allocations,
        "the method frame's loop must be scalar-replaced: allocated {allocations} \
         times, heap loop {heap_allocations} times"
    );
    let reader = compile_unchecked("say p.x\n");
    vm.run(&reader)
        .expect("the record materialized by the method frame must be readable");
    assert_eq!(vm.take_output(), vec!["1".to_string()]);
}

#[test]
fn edge_sra_break_after_active_write_materializes() {
    let turns = 200;
    let plain = format!(
        "set out to 0
set turn to 0
repeat {turns} times
    set turn to turn + 1
    if turn is {turns} then
        break
    end
    set out to out + 2
end
say out
"
    );
    let record_body = format!(
        "set out to 0
set turn to 0
repeat {turns} times
    set turn to turn + 1
    set p to {{x: 1}}
    set p.x to p.x + 1
    if turn is {turns} then
        break
    end
    set out to out + p.x
end
"
    );
    let record = format!("{record_body}say out\n");
    let heap = format!("{record_body}say out\nsay p\n");

    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (mut vm, output, value, allocations) = run_counted_vm(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(
        output,
        vec![(2 * (turns - 1)).to_string()],
        "the `break` must stop after the turn's active field write without \
         changing the summed result"
    );
    assert!(
        allocations + turns / 2 < heap_allocations,
        "a loop broken after an active scalar write must still be scalar-replaced: \
         allocated {allocations} times, heap loop {heap_allocations} times"
    );
    let reader = compile_unchecked("say p.x\n");
    vm.run(&reader)
        .expect("the record active at `break` must materialize when the frame ends");
    assert_eq!(vm.take_output(), vec!["2".to_string()]);
}

#[test]
fn edge_sra_skip_reenters_loop_top_with_active_scalar() {
    let turns = 200;
    let skipped = 100;
    let plain = format!(
        "set out to 0
set turn to 0
repeat {turns} times
    set turn to turn + 1
    if turn is less than or equal to {skipped} then
        skip
    end
    set out to out + 2
end
say out
"
    );
    let record_body = format!(
        "set out to 0
set turn to 0
repeat {turns} times
    set turn to turn + 1
    set p to {{x: 1}}
    set p.x to p.x + 1
    if turn is less than or equal to {skipped} then
        skip
    end
    set out to out + p.x
end
"
    );
    let record = format!("{record_body}say out\n");
    let heap = format!("{record_body}say out\nsay p\n");

    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (mut vm, output, value, allocations) = run_counted_vm(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(
        output,
        vec![(2 * (turns - skipped)).to_string()],
        "`skip` must re-enter the loop top with the active scalar state intact"
    );
    assert!(
        allocations + turns / 2 < heap_allocations,
        "a loop whose turns `skip` after an active scalar write must still be \
         scalar-replaced: allocated {allocations} times, heap loop \
         {heap_allocations} times"
    );
    let reader = compile_unchecked("say p.x\n");
    vm.run(&reader)
        .expect("the scalar record must materialize after skipped turns");
    assert_eq!(vm.take_output(), vec!["2".to_string()]);
}

#[test]
fn sra_two_candidates_in_one_block_materialize_both() {
    let turns = 200;
    let plain = format!(
        "set out to 0
repeat {turns} times
    set out to out + 6
end
say out
"
    );
    let record_body = format!(
        "set out to 0
repeat {turns} times
    set p to {{x: 1, y: 2}}
    set q to {{y: 3, x: 4}}
    set p.x to p.x + 1
    set q.y to q.y + 1
    set out to out + p.x + q.y
end
"
    );
    let record = format!("{record_body}say out\n");
    let heap = format!("{record_body}say out\nsay p\nsay q\n");

    let (plain_output, plain_value, _) = run_counted(&plain);
    let (_, _, heap_allocations) = run_counted(&heap);
    let (mut vm, output, value, allocations) = run_counted_vm(&record);
    assert_eq!(output, plain_output);
    assert_eq!(value, plain_value);
    assert_eq!(
        output,
        vec![(6 * turns).to_string()],
        "two scalar-replaced records in one block must stay independent"
    );
    assert!(
        allocations + turns < heap_allocations,
        "both candidates in the block must be scalar-replaced: allocated \
         {allocations} times, heap loop {heap_allocations} times"
    );
    let reader = compile_unchecked(
        "say p.x
say p.y
say q.x
say q.y
",
    );
    vm.run(&reader)
        .expect("both materialized records must be readable from globals");
    assert_eq!(
        vm.take_output(),
        vec!["2", "2", "4", "4"],
        "both candidate records must materialize their final field values"
    );
}

#[test]
fn edge_sra_global_function_called_from_imported_module_binds_like_plain_store() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-187-sra-module")
        .join("imported-module-global-function");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules directory must be creatable");
    fs::write(
        dir.join("modules/Caller.rb"),
        "module Caller\n\
         \x20   to invoke_record(p)\n\
         \x20       make_record()\n\
         \x20       give back p.x\n\
         \x20   end\n\
         \x20   to invoke_plain(p)\n\
         \x20       make_plain()\n\
         \x20       give back p\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    )
    .expect("the imported module file must be writable");

    let source = "\
set p to 0
to make_record()
    set p to {x: 1}
end
to make_plain()
    set p to 2
end
import Caller
say Caller.invoke_record(0)
say Caller.invoke_plain(0)
say p
";
    let tokens = Lexer::tokenize(source).expect("the module-call fixture must lex");
    let ast = redblue::parser::parse(tokens).expect("the module-call fixture must parse");
    redblue::analyzer::analyze_in(&ast, &dir).expect("the module-call fixture must analyze");
    let chunk = compile_program(&ast).expect("the module-call fixture must compile");
    let mut vm = BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    vm.run(&chunk)
        .expect("the module-call fixture must run on the bytecode VM");
    assert_eq!(
        vm.take_output(),
        vec!["1", "2", "0"],
        "a record-literal candidate and an ordinary store called from an imported \
         module must write to the same `store_target` (the caller's local parameter) \
         without publishing the record to globals"
    );
}
