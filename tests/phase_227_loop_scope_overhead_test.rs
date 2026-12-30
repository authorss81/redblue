//! Phase 227: non-capturing loop turns must not allocate a fresh scope/map per
//! iteration.
//!
//! Phase 217 gives every `for each` / `for ... from` turn its own lexical
//! scope so closures capture each turn's bindings. A loop with no capturing
//! closure only needs the same bindings isolated per turn, not a new heap
//! allocation every time through. These tests pin the zero-allocation path and
//! the semantics it must preserve on both engines.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;

use redblue::bytecode::vm::BytecodeVm;

struct CountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

/// Serializes the tests in this file so another test's collection cadence or
/// allocations cannot bleed into a measured run on the shared process heap.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial_test() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(|counting| counting.get()) {
            ALLOCATIONS.with(|count| count.set(count.get() + 1));
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(|counting| counting.get()) {
            ALLOCATIONS.with(|count| count.set(count.get() + 1));
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.with(|counting| counting.get()) {
            ALLOCATIONS.with(|count| count.set(count.get() + 1));
        }
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn parse(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

fn measured<T>(f: impl FnOnce() -> T) -> (T, usize) {
    redblue::collect_cycles();
    let before = ALLOCATIONS.with(|count| count.get());
    COUNTING.with(|counting| counting.set(true));
    let result = f();
    COUNTING.with(|counting| counting.set(false));
    let after = ALLOCATIONS.with(|count| count.get());
    (result, after - before)
}

fn range_loop_source(turns: usize) -> String {
    format!(
        "set total to 0\n\
         for each i from 1 to {turns}\n\
             set local to i + 1\n\
             set total to total + local\n\
         end\n\
         total\n"
    )
}

fn interpreter_allocations(source: &str) -> usize {
    let program = parse(source);
    let mut vm = redblue::Vm::new();
    vm.set_echo(false);
    let (result, allocations) = measured(|| vm.run(&program));
    result.expect("program should run");
    allocations
}

fn bytecode_allocations(source: &str) -> usize {
    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    // Leave hot-loop profiling at its production default. Both measured turn
    // counts cross the one-time lowering threshold exactly once, so the
    // threshold allocation cancels out and any remaining growth is per-turn.
    assert!(
        vm.hot_loop_profiling(),
        "bytecode VM must measure the shipped default hot-loop profiling mode"
    );
    let (result, allocations) = measured(|| vm.run(&chunk));
    result.expect("program should run");
    allocations
}

fn while_loop_source(turns: usize) -> String {
    format!(
        "set i to 0\n\
         set total to 0\n\
         while i < {turns}\n\
             set i to i + 1\n\
             set total to total + i\n\
         end\n\
         total\n"
    )
}

#[track_caller]
fn assert_both_yield(source: &str, expected: &str) {
    let program = parse(source);
    let (_vm, tree) = redblue::run_isolated(&program);
    let tree = tree.unwrap_or_else(|error| panic!("tree-walker failed: {error:?}\n{source}"));
    assert_eq!(tree.to_string(), expected, "tree-walker\n{source}");

    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM failed: {error:?}\n{source}"));
    assert_eq!(bytecode.to_string(), expected, "bytecode VM\n{source}");
}

#[track_caller]
fn assert_both_error_containing(source: &str, expected: &str) {
    let program = parse(source);
    let (_vm, tree) = redblue::run_isolated(&program);
    let tree = tree.expect_err("the tree-walker should have failed");
    assert!(
        tree.to_string().contains(expected),
        "tree-walker error {tree:?} should contain {expected:?}\n{source}"
    );

    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let bytecode = vm
        .run(&chunk)
        .expect_err("the bytecode VM should have failed");
    assert!(
        bytecode.to_string().contains(expected),
        "bytecode error {bytecode:?} should contain {expected:?}\n{source}"
    );
}

#[test]
fn edge_non_capturing_for_each_loop_allocates_nothing_per_turn_on_both_engines() {
    let _serial = serial_test();
    let small = range_loop_source(20);
    let big = range_loop_source(1020);
    let above_small = range_loop_source(1100);
    let above_big = range_loop_source(2100);

    let interpreter_small = interpreter_allocations(&small);
    let interpreter_big = interpreter_allocations(&big);
    assert!(
        interpreter_big <= interpreter_small + 16,
        "interpreter allocated {interpreter_big} times for 1020 turns vs \
         {interpreter_small} for 20 turns (per-turn scope allocation still present)"
    );

    let bytecode_small = bytecode_allocations(&above_small);
    let bytecode_big = bytecode_allocations(&above_big);
    assert!(
        bytecode_big <= bytecode_small + 16,
        "bytecode VM allocated {bytecode_big} times for 2100 turns vs \
         {bytecode_small} for 1100 turns above the hot-loop threshold \
         (per-turn scope allocation still present)"
    );
}

#[test]
fn edge_non_capturing_while_loop_allocates_nothing_per_turn_on_both_engines() {
    let _serial = serial_test();
    let small = while_loop_source(20);
    let big = while_loop_source(1020);
    let above_small = while_loop_source(1100);
    let above_big = while_loop_source(2100);

    let interpreter_small = interpreter_allocations(&small);
    let interpreter_big = interpreter_allocations(&big);
    assert!(
        interpreter_big <= interpreter_small + 16,
        "interpreter allocated {interpreter_big} times for 1020 while turns vs \
         {interpreter_small} for 20 turns"
    );

    let bytecode_small = bytecode_allocations(&above_small);
    let bytecode_big = bytecode_allocations(&above_big);
    assert!(
        bytecode_big <= bytecode_small + 16,
        "bytecode VM allocated {bytecode_big} times for 2100 while turns vs \
         {bytecode_small} for 1100 while turns above the hot-loop threshold"
    );
}

#[test]
fn edge_default_hot_loop_profiling_keeps_per_turn_allocations_flat_above_threshold() {
    let _serial = serial_test();
    assert_eq!(
        BytecodeVm::new().hot_loop_threshold(),
        1000,
        "default hot-loop threshold changed; update the above-threshold turn counts"
    );

    let chunk_small =
        redblue::compile_source(&range_loop_source(1100)).expect("source should compile");
    let mut small_vm = BytecodeVm::new();
    small_vm.set_echo(false);
    assert!(small_vm.hot_loop_profiling());
    let (small_result, small_allocations) = measured(|| small_vm.run(&chunk_small));
    small_result.expect("small above-threshold program should run");
    assert!(
        small_vm.hot_loops_lowered() >= 1 || small_vm.hot_loop_lowering_fallbacks() >= 1,
        "the loop must cross the default hot-loop threshold"
    );

    let chunk_big =
        redblue::compile_source(&range_loop_source(2100)).expect("source should compile");
    let mut big_vm = BytecodeVm::new();
    big_vm.set_echo(false);
    assert!(big_vm.hot_loop_profiling());
    let (big_result, big_allocations) = measured(|| big_vm.run(&chunk_big));
    big_result.expect("big above-threshold program should run");
    assert!(
        big_vm.hot_loops_lowered() >= 1 || big_vm.hot_loop_lowering_fallbacks() >= 1,
        "the loop must cross the default hot-loop threshold"
    );

    assert!(
        big_allocations <= small_allocations + 16,
        "default bytecode mode allocated {big_allocations} times for 2100 turns vs \
         {small_allocations} for 1100 turns (per-turn scope allocation still present)"
    );
}

#[test]
fn edge_reused_scope_keeps_empty_singleton_and_unicode_turn_captures_distinct_on_both_engines() {
    let _serial = serial_test();
    assert_both_yield(
        "
        set fs to []
        for each i in []
            set never_born to i
            set fs to push(fs, to () give back never_born end)
        end
        set empty_count to length(fs)
        for each only in [7]
            set only_copy to only * 2
            set fs to push(fs, to () give back only_copy end)
        end
        for each snippet in [\"\", \"café 🚀\", \"漢字\"]
            set label to snippet + \"!\"
            set fs to push(fs, to () give back label end)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back [empty_count, out]
        ",
        "[0, [14, !, café 🚀!, 漢字!]]",
    );
}

#[test]
fn edge_failed_turn_does_not_corrupt_reused_scope_on_both_engines() {
    let _serial = serial_test();
    assert_both_yield(
        "
        set fs to []
        set caught to 0
        for each i in [1, 2, 3]
            try
                if i is 2 then
                    set bad to [10, 20][i]
                end
                set x to i * 10
                set fs to push(fs, to () give back x end)
            catch error
                set caught to caught + 1
            end
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back [out, caught]
        ",
        "[[10, 30], 1]",
    );

    assert_both_error_containing(
        "for each i in [1, 2]\n    set bad to i + \"one\"\nend\n",
        "Cannot add non-numbers",
    );
    assert_both_error_containing(
        "set xs to [1]\nfor each i in [1, 2]\n    set bad to xs[i]\nend\n",
        "Index 1 is out of bounds",
    );
}

#[test]
fn edge_malformed_loop_source_and_iteration_limit_fail_cleanly_on_both_engines() {
    let _serial = serial_test();
    let malformed = "for each i from 1 to\n    set x to i\nend\n";
    let tokens =
        redblue::lexer::Lexer::tokenize(malformed).expect("malformed loop should tokenize");
    assert!(
        redblue::parser::parse(tokens).is_err(),
        "a truncated loop header must be a parser error"
    );
    assert!(
        redblue::compile_source(malformed).is_err(),
        "a truncated loop header must be a compile error"
    );

    let limited = "set total to 0\n\
                   for each i from 1 to 10\n\
                       set x to i\n\
                       set total to total + x\n\
                   end\n";
    let program = parse(limited);
    let mut tree = redblue::Vm::with_max_iterations(5);
    tree.set_echo(false);
    let tree_error = tree
        .run(&program)
        .expect_err("the tree-walker should stop at the iteration limit");
    assert!(
        tree_error.to_string().contains("Maximum of 5 iterations"),
        "tree-walker limit error: {tree_error}"
    );

    let chunk = redblue::compile_source(limited).expect("limited source should compile");
    let mut bytecode = BytecodeVm::with_max_iterations(5);
    bytecode.set_echo(false);
    let bytecode_error = bytecode
        .run(&chunk)
        .expect_err("the bytecode VM should stop at the iteration limit");
    assert!(
        bytecode_error
            .to_string()
            .contains("Maximum of 5 iterations"),
        "bytecode VM limit error: {bytecode_error}"
    );
}

#[test]
fn edge_nested_loops_and_recursive_calls_keep_reused_scopes_isolated_on_both_engines() {
    let _serial = serial_test();
    assert_both_yield(
        "
        to fact(n)
            if n < 2 then
                give back 1
            end
            give back n * fact(n - 1)
        end
        set fs to []
        set total to 0
        for each i in [1, 2]
            set outer to i * 10
            for each j in [1, 2]
                set inner to outer + j
                set fs to push(fs, to () give back inner end)
            end
            set total to total + fact(i + 1)
        end
        set out to []
        for each f in fs
            set out to push(out, f())
        end
        give back [total, out]
        ",
        "[8, [11, 12, 21, 22]]",
    );

    assert_both_error_containing(
        "
        for each i in [1, 2]
            set only_inside to i
        end
        give back only_inside
        ",
        "Unknown variable 'only_inside'",
    );
}

#[test]
fn edge_malformed_constant_text_instructions_report_instruction_span() {
    use redblue::bytecode::{Block, BlockKind, Chunk, Constant, Instruction, Opcode};
    use redblue::Span;

    let chunk_with = |opcode: Opcode, arg: u32, line: usize, column: usize| Chunk {
        constants: vec![Constant::Number(1.0)],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![Instruction {
                opcode,
                arg,
                aux: 0,
                line: line as u32,
                column: column as u32,
            }],
            blocks: Vec::new(),
        },
    };

    // Every instruction that borrowed its name through `with_constant_text`
    // must report a malformed constant-pool entry at the instruction's own
    // line and column, not at an outer or unknown position.
    for (offset, opcode) in [Opcode::Load, Opcode::Store, Opcode::Drop]
        .into_iter()
        .enumerate()
    {
        let line = 10 + offset;
        let column = 4 + offset;

        let wrong_type = chunk_with(opcode, 0, line, column);
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let error = vm
            .run(&wrong_type)
            .expect_err("a non-text constant used as a name must be refused");
        assert!(
            error
                .to_string()
                .contains("bytecode expects a name at constant 0"),
            "unexpected message for {opcode:?}: {error}"
        );
        assert_eq!(
            error.span(),
            Some(&Span::new(line, column)),
            "wrong-type constant error for {opcode:?} lost its instruction span"
        );

        let out_of_range = chunk_with(opcode, 5, line + 20, column + 20);
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let error = vm
            .run(&out_of_range)
            .expect_err("an out-of-range constant index must be refused");
        assert!(
            error
                .to_string()
                .contains("bytecode names constant 5, and the pool holds 1"),
            "unexpected message for {opcode:?}: {error}"
        );
        assert_eq!(
            error.span(),
            Some(&Span::new(line + 20, column + 20)),
            "out-of-range constant error for {opcode:?} lost its instruction span"
        );
    }
}
