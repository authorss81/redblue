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
use redblue::bytecode::{Block, BlockKind, Chunk, Constant, Instruction, Opcode};
use redblue::compile_source;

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

/// Runs `source` on the bytecode VM and returns its printed lines, final value
/// as text, and the allocations made while the program ran.
fn run_counted(source: &str) -> (Vec<String>, String, usize) {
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
    (output, value, allocations)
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

    let (plain_output, plain_value, plain_allocations) = run_counted(&plain);
    let (record_output, record_value, record_allocations) = run_counted(&temporary);

    assert_eq!(
        record_output, plain_output,
        "both loops must print the same"
    );
    assert_eq!(record_value, plain_value, "both loops must end the same");
    assert!(
        record_allocations <= plain_allocations + 64,
        "a non-escaping temporary record must not allocate per loop turn: \
         record loop allocated {record_allocations} times, plain loop \
         {plain_allocations} times over {turns} turns"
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
                },
                Instruction {
                    opcode: Opcode::LoadProperty,
                    arg: 1,
                    aux: 0,
                    line: 1,
                },
                Instruction {
                    opcode: Opcode::Say,
                    arg: 0,
                    aux: 0,
                    line: 1,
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
    let result = vm.run(&chunk);
    assert!(
        result.is_err(),
        "adding a text value to a scalar-replaced record field must fail cleanly"
    );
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

    let (plain_output, plain_value, plain_allocations) = run_counted(&plain);
    let (empty_output, empty_value, empty_allocations) = run_counted(&empty);

    assert_eq!(empty_output, plain_output);
    assert_eq!(empty_value, plain_value);
    assert!(
        empty_allocations <= plain_allocations + 64,
        "an empty non-escaping record temporary must not allocate per turn: \
         empty loop allocated {empty_allocations} times, plain loop \
         {plain_allocations} times over {turns} turns"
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
